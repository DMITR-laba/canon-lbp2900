use async_trait::async_trait;
use capt_core::PrinterTransport;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::Mutex;
use windows::core::GUID;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
    SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    SP_DEVICE_INTERFACE_DATA,
};
use windows::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_OVERLAPPED,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, DeviceIoControl, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

const GUID_DEVINTERFACE_USBPRINT: GUID = GUID::from_u128(0x28d78fad_5a12_11d1_ae5b_0000f803a8c2);
const GENERIC_READ_FLAG: u32 = 0x8000_0000;
const GENERIC_WRITE_FLAG: u32 = 0x4000_0000;
const IOCTL_USBPRINT_GET_1284_ID: u32 = 2228276;
const ERROR_IO_PENDING_CODE: u32 = 997;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbIoOpStatus {
    Completed,
    TimedOut,
    Error,
}

#[derive(Debug, Clone, Copy)]
pub struct UsbIoOpResult {
    pub status: UsbIoOpStatus,
    pub bytes_transferred: usize,
    pub win32_error: u32,
}

pub trait UsbNativeBackend: Send + Sync {
    fn find_canon_lbp2900_paths(&self) -> Vec<String>;
    fn open_device(&self, path: &str) -> Result<isize, u32>;
    fn close_device(&self, handle: isize);
    fn try_get_device_id(&self, handle: isize, buffer: &mut [u8]) -> Result<usize, u32>;
    fn write_overlapped(&self, handle: isize, buf: &[u8], timeout_ms: u32) -> UsbIoOpResult;
    fn read_overlapped(&self, handle: isize, buf: &mut [u8], timeout_ms: u32) -> UsbIoOpResult;
}

pub struct Win32UsbBackend;

impl Win32UsbBackend {
    pub fn find_paths() -> Vec<String> {
        let mut paths = Vec::new();
        unsafe {
            let class_guid = GUID_DEVINTERFACE_USBPRINT;
            let dev_info = match SetupDiGetClassDevsW(
                Some(&class_guid),
                None,
                None,
                DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
            ) {
                Ok(h) => h,
                Err(_) => return paths,
            };
            if dev_info.is_invalid() {
                return paths;
            }
            let mut iface_data = SP_DEVICE_INTERFACE_DATA {
                cbSize: std::mem::size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                ..Default::default()
            };
            let mut idx = 0u32;
            while SetupDiEnumDeviceInterfaces(
                dev_info,
                None,
                &class_guid,
                idx,
                &mut iface_data,
            )
            .is_ok()
            {
                idx += 1;
                let mut req_size = 0u32;
                let _ = SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface_data,
                    None,
                    0,
                    Some(&mut req_size),
                    None,
                );
                if req_size <= 4 {
                    continue;
                }
                let mut detail_buf = vec![0u8; req_size as usize];
                // SP_DEVICE_INTERFACE_DETAIL_DATA_W.cbSize on x64 is 8 bytes
                let cb_size: u32 = if std::mem::size_of::<usize>() == 8 { 8 } else { 6 };
                detail_buf[0..4].copy_from_slice(&cb_size.to_le_bytes());
                if SetupDiGetDeviceInterfaceDetailW(
                    dev_info,
                    &iface_data,
                    Some(detail_buf.as_mut_ptr() as *mut _),
                    req_size,
                    None,
                    None,
                )
                .is_ok()
                {
                    let u16_slice = std::slice::from_raw_parts(
                        detail_buf[4..].as_ptr() as *const u16,
                        (detail_buf.len() - 4) / 2,
                    );
                    let end = u16_slice.iter().position(|&c| c == 0).unwrap_or(u16_slice.len());
                    let path = String::from_utf16_lossy(&u16_slice[..end]);
                    let up = path.to_ascii_uppercase();
                    if up.contains("VID_04A9") && up.contains("PID_2676") {
                        paths.push(path);
                    }
                }
            }
            let _ = SetupDiDestroyDeviceInfoList(dev_info);
        }
        paths
    }
}

impl UsbNativeBackend for Win32UsbBackend {
    fn find_canon_lbp2900_paths(&self) -> Vec<String> {
        Self::find_paths()
    }

    fn open_device(&self, path: &str) -> Result<isize, u32> {
        let wide: Vec<u16> = OsStr::new(path).encode_wide().chain(Some(0)).collect();
        unsafe {
            match CreateFileW(
                windows::core::PCWSTR(wide.as_ptr()),
                GENERIC_READ_FLAG | GENERIC_WRITE_FLAG,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(FILE_FLAG_OVERLAPPED.0),
                None,
            ) {
                Ok(h) if h != INVALID_HANDLE_VALUE => Ok(h.0 as isize),
                _ => Err(GetLastError().0),
            }
        }
    }

    fn close_device(&self, handle: isize) {
        if handle != 0 && handle != -1 {
            unsafe {
                let _ = CloseHandle(HANDLE(handle as *mut _));
            }
        }
    }

    fn try_get_device_id(&self, handle: isize, buffer: &mut [u8]) -> Result<usize, u32> {
        let mut bytes_ret = 0u32;
        unsafe {
            if DeviceIoControl(
                HANDLE(handle as *mut _),
                IOCTL_USBPRINT_GET_1284_ID,
                None,
                0,
                Some(buffer.as_mut_ptr() as *mut _),
                buffer.len() as u32,
                Some(&mut bytes_ret),
                None,
            )
            .is_ok()
            {
                Ok(bytes_ret as usize)
            } else {
                Err(GetLastError().0)
            }
        }
    }

    fn write_overlapped(&self, handle: isize, buf: &[u8], timeout_ms: u32) -> UsbIoOpResult {
        unsafe {
            let Ok(ev) = CreateEventW(None, true, false, None) else {
                return UsbIoOpResult {
                    status: UsbIoOpStatus::Error,
                    bytes_transferred: 0,
                    win32_error: GetLastError().0,
                };
            };
            let mut ov = Box::new(OVERLAPPED {
                hEvent: ev,
                ..Default::default()
            });
            let mut written = 0u32;
            let res = WriteFile(
                HANDLE(handle as *mut _),
                Some(buf),
                Some(&mut written),
                Some(ov.as_mut()),
            );
            let out = finish_overlapped(handle, res, written, ev, ov.as_mut(), timeout_ms);
            let _ = CloseHandle(ev);
            out
        }
    }

    fn read_overlapped(&self, handle: isize, buf: &mut [u8], timeout_ms: u32) -> UsbIoOpResult {
        unsafe {
            let Ok(ev) = CreateEventW(None, true, false, None) else {
                return UsbIoOpResult {
                    status: UsbIoOpStatus::Error,
                    bytes_transferred: 0,
                    win32_error: GetLastError().0,
                };
            };
            let mut ov = Box::new(OVERLAPPED {
                hEvent: ev,
                ..Default::default()
            });
            let mut read_bytes = 0u32;
            let res = ReadFile(
                HANDLE(handle as *mut _),
                Some(buf),
                Some(&mut read_bytes),
                Some(ov.as_mut()),
            );
            let out = finish_overlapped(handle, res, read_bytes, ev, ov.as_mut(), timeout_ms);
            let _ = CloseHandle(ev);
            out
        }
    }
}

unsafe fn finish_overlapped(
    handle: isize,
    res: windows::core::Result<()>,
    immediate_bytes: u32,
    ev: HANDLE,
    ov: *mut OVERLAPPED,
    timeout_ms: u32,
) -> UsbIoOpResult {
    if res.is_ok() {
        return UsbIoOpResult {
            status: UsbIoOpStatus::Completed,
            bytes_transferred: immediate_bytes as usize,
            win32_error: 0,
        };
    }
    let err = GetLastError().0;
    if err != ERROR_IO_PENDING_CODE {
        return UsbIoOpResult {
            status: UsbIoOpStatus::Error,
            bytes_transferred: 0,
            win32_error: err,
        };
    }
    if WaitForSingleObject(ev, timeout_ms) != WAIT_OBJECT_0 {
        let _ = CancelIoEx(HANDLE(handle as *mut _), Some(ov));
        let mut dummy = 0u32;
        let _ = GetOverlappedResult(HANDLE(handle as *mut _), ov, &mut dummy, true);
        return UsbIoOpResult {
            status: UsbIoOpStatus::TimedOut,
            bytes_transferred: 0,
            win32_error: 0,
        };
    }
    let mut transferred = 0u32;
    if GetOverlappedResult(HANDLE(handle as *mut _), ov, &mut transferred, false).is_ok() {
        UsbIoOpResult {
            status: UsbIoOpStatus::Completed,
            bytes_transferred: transferred as usize,
            win32_error: 0,
        }
    } else {
        UsbIoOpResult {
            status: UsbIoOpStatus::Error,
            bytes_transferred: 0,
            win32_error: GetLastError().0,
        }
    }
}

struct InnerState {
    handle: isize,
    last_error: Option<String>,
    device_path: Option<String>,
}

pub struct UsbPrintTransport {
    backend: Arc<dyn UsbNativeBackend>,
    io_lock: Mutex<()>,
    state: StdMutex<InnerState>,
    pub io_timeout_ms: u32,
    pub reconnect_delay_ms: u64,
}

impl UsbPrintTransport {
    pub fn new() -> Self {
        Self::with_backend(Arc::new(Win32UsbBackend))
    }

    pub fn with_backend(backend: Arc<dyn UsbNativeBackend>) -> Self {
        Self {
            backend,
            io_lock: Mutex::new(()),
            state: StdMutex::new(InnerState {
                handle: -1,
                last_error: None,
                device_path: None,
            }),
            io_timeout_ms: 5000,
            reconnect_delay_ms: 150,
        }
    }

    pub fn is_recoverable_handle_error(err: u32) -> bool {
        matches!(err, 5 | 6 | 22 | 31 | 995 | 1167)
    }

    pub fn last_error(&self) -> Option<String> {
        self.state.lock().unwrap().last_error.clone()
    }

    pub fn ensure_open(&self) -> bool {
        let mut st = self.state.lock().unwrap();
        if st.handle != -1 {
            return true;
        }
        let paths = self.backend.find_canon_lbp2900_paths();
        let Some(first) = paths.into_iter().next() else {
            st.last_error = Some("Canon LBP2900 не найден на шине USB (VID_04A9&PID_2676).".to_string());
            return false;
        };
        st.device_path = Some(first.clone());
        match self.backend.open_device(&first) {
            Ok(h) => {
                st.handle = h;
                st.last_error = None;
                true
            }
            Err(code) => {
                let msg = match code {
                    32 => "Порт USB занят другим процессом (ERROR_SHARING_VIOLATION — возможно, активна старая очередь CNAB4).".to_string(),
                    5 => "Отказано в доступе к usbprint.sys (Win32=5 — возможно, порт занят или сработал USB Selective Suspend).".to_string(),
                    _ => format!("Ошибка открытия usbprint.sys: Win32={code}"),
                };
                st.last_error = Some(msg);
                false
            }
        }
    }

    pub fn close_handle(&self) {
        let mut st = self.state.lock().unwrap();
        if st.handle != -1 {
            let h = st.handle;
            st.handle = -1;
            self.backend.close_device(h);
        }
    }

    fn current_handle(&self) -> isize {
        self.state.lock().unwrap().handle
    }
}

impl Default for UsbPrintTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for UsbPrintTransport {
    fn drop(&mut self) {
        self.close_handle();
    }
}

#[async_trait]
impl PrinterTransport for UsbPrintTransport {
    fn is_connected(&self) -> bool {
        self.current_handle() != -1
    }

    async fn try_get_device_id(&self) -> Option<String> {
        let _g = self.io_lock.lock().await;
        let mut buf = [0u8; 1024];
        for attempt in 0..2 {
            if !self.ensure_open() {
                return None;
            }
            let h = self.current_handle();
            match self.backend.try_get_device_id(h, &mut buf) {
                Ok(n) => {
                    let s = if n > 2 {
                        String::from_utf8_lossy(&buf[2..n]).trim_end_matches('\0').to_string()
                    } else {
                        String::from_utf8_lossy(&buf[..n]).trim_end_matches('\0').to_string()
                    };
                    return Some(s);
                }
                Err(code) => {
                    if !Self::is_recoverable_handle_error(code) {
                        return None;
                    }
                    self.close_handle();
                    if attempt == 0 && self.reconnect_delay_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(self.reconnect_delay_ms)).await;
                    }
                }
            }
        }
        None
    }

    async fn write_bytes(&self, data: &[u8]) -> Result<(), String> {
        let _g = self.io_lock.lock().await;
        for attempt in 0..3 {
            if !self.ensure_open() {
                return Err(self.last_error().unwrap_or_else(|| "Принтер не подключён.".to_string()));
            }
            let h = self.current_handle();
            let mut offset = 0usize;
            let mut retry_from_start = false;
            while offset < data.len() {
                let chunk_len = 4096usize.min(data.len() - offset);
                let res = self.backend.write_overlapped(h, &data[offset..offset + chunk_len], self.io_timeout_ms);
                match res.status {
                    UsbIoOpStatus::TimedOut => {
                        self.close_handle();
                        return Err("Таймаут записи в Canon LBP2900.".to_string());
                    }
                    UsbIoOpStatus::Error => {
                        self.close_handle();
                        if offset == 0 && attempt < 2 && Self::is_recoverable_handle_error(res.win32_error) {
                            retry_from_start = true;
                            break;
                        }
                        return Err(format!("Ошибка WriteFile: Win32={}", res.win32_error));
                    }
                    UsbIoOpStatus::Completed => {
                        if res.bytes_transferred == 0 {
                            self.close_handle();
                            return Err("Ошибка WriteFile: записано 0 байт.".to_string());
                        }
                        offset += res.bytes_transferred;
                    }
                }
            }
            if !retry_from_start {
                return Ok(());
            }
            if self.reconnect_delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(self.reconnect_delay_ms)).await;
            }
        }
        Ok(())
    }

    async fn read_bytes(&self, max_bytes: usize) -> Result<Vec<u8>, String> {
        if max_bytes == 0 {
            return Ok(Vec::new());
        }
        let _g = self.io_lock.lock().await;
        let mut buf = vec![0u8; max_bytes];
        for attempt in 0..3 {
            if !self.ensure_open() {
                return Err(self.last_error().unwrap_or_else(|| "Принтер не подключён.".to_string()));
            }
            let h = self.current_handle();
            let res = self.backend.read_overlapped(h, &mut buf, self.io_timeout_ms);
            match res.status {
                UsbIoOpStatus::TimedOut => return Ok(Vec::new()),
                UsbIoOpStatus::Error => {
                    self.close_handle();
                    if attempt < 2 && Self::is_recoverable_handle_error(res.win32_error) {
                        if self.reconnect_delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(self.reconnect_delay_ms)).await;
                        }
                        continue;
                    }
                    return Err(format!("Ошибка ReadFile: Win32={}", res.win32_error));
                }
                UsbIoOpStatus::Completed => {
                    if res.bytes_transferred == 0 {
                        return Ok(Vec::new());
                    }
                    buf.truncate(res.bytes_transferred);
                    return Ok(buf);
                }
            }
        }
        Ok(Vec::new())
    }
}
