// SPDX-License-Identifier: GPL-2.0-or-later
use std::{
    fs::{File, OpenOptions},
    io,
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::{null, null_mut},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Devices::{
        DeviceAndDriverInstallation::{
            CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CR_BUFFER_SMALL, CR_SUCCESS,
        },
        HumanInterfaceDevice::{
            HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid, HidD_GetPreparsedData,
            HidP_GetCaps, HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS,
        },
    },
    Foundation::{ERROR_IO_PENDING, WAIT_TIMEOUT},
    Storage::FileSystem::{ReadFile, WriteFile, FILE_FLAG_OVERLAPPED},
    System::{
        Threading::CreateEventW,
        IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED},
    },
};

fn interfaces() -> io::Result<Vec<u16>> {
    let mut guid = unsafe { std::mem::zeroed() };
    unsafe { HidD_GetHidGuid(&mut guid) };
    let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
    loop {
        let mut len = 0;
        let rc = unsafe { CM_Get_Device_Interface_List_SizeW(&mut len, &guid, null(), flags) };
        if rc != CR_SUCCESS {
            return Err(io::Error::other(format!("无法获取 HID 接口列表长度：{rc}")));
        }
        let mut paths = vec![0; len as usize];
        match unsafe {
            CM_Get_Device_Interface_ListW(&guid, null(), paths.as_mut_ptr(), len, flags)
        } {
            CR_SUCCESS => return Ok(paths),
            CR_BUFFER_SMALL => continue, // 两次调用之间可能接入了新设备。
            rc => return Err(io::Error::other(format!("无法枚举 HID 接口：{rc}"))),
        }
    }
}

pub fn connected(file: &File) -> bool {
    let mut attrs = HIDD_ATTRIBUTES {
        Size: std::mem::size_of::<HIDD_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    (unsafe { HidD_GetAttributes(file.as_raw_handle(), &mut attrs) })
        && attrs.VendorID == 0x046a
        && attrs.ProductID == 0x0079
}

fn lighting(file: &File) -> bool {
    let mut data = 0;
    if !connected(file) || !unsafe { HidD_GetPreparsedData(file.as_raw_handle(), &mut data) } {
        return false;
    }
    let mut caps = HIDP_CAPS::default();
    let status = unsafe { HidP_GetCaps(data, &mut caps) };
    unsafe { HidD_FreePreparsedData(data) };
    // Col04 和 Col05 的 Usage 相同，只有灯光集合的输入和输出均为 64 字节。
    status == HIDP_STATUS_SUCCESS
        && caps.UsagePage == 0xff1c
        && caps.Usage == 0x0092
        && caps.InputReportByteLength == 64
        && caps.OutputReportByteLength == 64
}

pub fn open() -> io::Result<File> {
    let mut matches = Vec::new();
    for raw in interfaces()?.split(|&c| c == 0).filter(|p| !p.is_empty()) {
        let path = String::from_utf16_lossy(raw);
        if !path
            .to_ascii_lowercase()
            .contains("#vid_046a&pid_0079&mi_01&")
        {
            continue;
        }
        // 键盘和鼠标集合由系统独占，只请求读取元数据的权限。
        let probe = OpenOptions::new().access_mode(0).open(&path)?;
        if lighting(&probe) {
            matches.push(path);
        }
    }
    let [path] = matches.as_slice() else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "需要恰好一个 CHERRY 灯光接口，实际找到 {} 个",
                matches.len()
            ),
        ));
    };
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .open(path)?;
    if !lighting(&file) {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "CHERRY 灯光接口已变化",
        ));
    }
    Ok(file)
}

fn transfer(file: &File, data: &mut [u8; 64], write: bool, deadline: Instant) -> io::Result<()> {
    let event = unsafe { CreateEventW(null(), 1, 0, null()) };
    if event.is_null() {
        return Err(io::Error::last_os_error());
    }
    let event = unsafe { OwnedHandle::from_raw_handle(event) };
    let mut op = OVERLAPPED {
        hEvent: event.as_raw_handle(),
        ..Default::default()
    };
    let handle = file.as_raw_handle();
    let started = unsafe {
        if write {
            WriteFile(handle, data.as_ptr(), 64, null_mut(), &mut op)
        } else {
            ReadFile(handle, data.as_mut_ptr(), 64, null_mut(), &mut op)
        }
    };
    if started == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_IO_PENDING as i32) {
            return Err(err);
        }
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    let ms = remaining.as_nanos().div_ceil(1_000_000) as u32;
    let mut count = 0;
    if unsafe { GetOverlappedResultEx(handle, &op, &mut count, ms, 0) } == 0 {
        let err = io::Error::last_os_error();
        // CancelIoEx 仅请求取消。必须等驱动释放栈上的 OVERLAPPED 和报文缓冲区。
        unsafe {
            CancelIoEx(handle, &op);
            GetOverlappedResult(handle, &op, &mut count, 1);
        }
        if err.raw_os_error() == Some(WAIT_TIMEOUT as i32) {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "HID 传输超时"));
        }
        return Err(err);
    }
    if count != 64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("HID 传输不完整：{count}/64"),
        ));
    }
    Ok(())
}

pub fn exchange(file: &mut File, packet: &[u8; 64]) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_millis(700);
    let mut data = *packet;
    transfer(file, &mut data, true, deadline)?;
    while Instant::now() < deadline {
        transfer(file, &mut data, false, deadline)?;
        if data == *packet {
            return Ok(());
        }
    }
    Err(io::Error::new(io::ErrorKind::TimedOut, "HID 匹配响应超时"))
}
