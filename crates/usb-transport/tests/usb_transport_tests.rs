use capt_core::PrinterTransport;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use usb_transport::{UsbIoOpResult, UsbIoOpStatus, UsbNativeBackend, UsbPrintTransport};

struct FlakyBackend {
    next_handle: Mutex<isize>,
    open_count: Mutex<usize>,
    closed: Mutex<Vec<isize>>,
    written: Mutex<Vec<Vec<u8>>>,
    write_results: Mutex<VecDeque<UsbIoOpResult>>,
    read_results: Mutex<VecDeque<Result<Vec<u8>, u32>>>,
    dev_id_results: Mutex<VecDeque<Result<String, u32>>>,
}

impl FlakyBackend {
    fn new() -> Self {
        Self {
            next_handle: Mutex::new(100),
            open_count: Mutex::new(0),
            closed: Mutex::new(Vec::new()),
            written: Mutex::new(Vec::new()),
            write_results: Mutex::new(VecDeque::new()),
            read_results: Mutex::new(VecDeque::new()),
            dev_id_results: Mutex::new(VecDeque::new()),
        }
    }
}

impl UsbNativeBackend for FlakyBackend {
    fn find_canon_lbp2900_paths(&self) -> Vec<String> {
        vec![r"\\?\usb#vid_04a9&pid_2676#test".to_string()]
    }

    fn open_device(&self, _path: &str) -> Result<isize, u32> {
        *self.open_count.lock().unwrap() += 1;
        let mut h = self.next_handle.lock().unwrap();
        let cur = *h;
        *h += 1;
        Ok(cur)
    }

    fn close_device(&self, handle: isize) {
        self.closed.lock().unwrap().push(handle);
    }

    fn try_get_device_id(&self, _handle: isize, buffer: &mut [u8]) -> Result<usize, u32> {
        match self.dev_id_results.lock().unwrap().pop_front() {
            Some(Ok(id)) => {
                let bytes = id.as_bytes();
                buffer[0] = 0;
                buffer[1] = (bytes.len() + 2) as u8;
                buffer[2..2 + bytes.len()].copy_from_slice(bytes);
                Ok(bytes.len() + 2)
            }
            Some(Err(e)) => Err(e),
            None => Err(5),
        }
    }

    fn write_overlapped(&self, _handle: isize, buf: &[u8], _timeout_ms: u32) -> UsbIoOpResult {
        if let Some(res) = self.write_results.lock().unwrap().pop_front() {
            if res.status == UsbIoOpStatus::Completed {
                self.written.lock().unwrap().push(buf.to_vec());
            }
            return res;
        }
        self.written.lock().unwrap().push(buf.to_vec());
        UsbIoOpResult {
            status: UsbIoOpStatus::Completed,
            bytes_transferred: buf.len(),
            win32_error: 0,
        }
    }

    fn read_overlapped(&self, _handle: isize, buf: &mut [u8], _timeout_ms: u32) -> UsbIoOpResult {
        match self.read_results.lock().unwrap().pop_front() {
            Some(Ok(data)) => {
                let n = data.len().min(buf.len());
                buf[..n].copy_from_slice(&data[..n]);
                UsbIoOpResult {
                    status: UsbIoOpStatus::Completed,
                    bytes_transferred: n,
                    win32_error: 0,
                }
            }
            Some(Err(code)) => UsbIoOpResult {
                status: UsbIoOpStatus::Error,
                bytes_transferred: 0,
                win32_error: code,
            },
            None => UsbIoOpResult {
                status: UsbIoOpStatus::Completed,
                bytes_transferred: 0,
                win32_error: 0,
            },
        }
    }
}

#[tokio::test]
async fn write_reopens_and_retries_on_win32_access_denied() {
    let backend = Arc::new(FlakyBackend::new());
    backend.write_results.lock().unwrap().push_back(UsbIoOpResult {
        status: UsbIoOpStatus::Error,
        bytes_transferred: 0,
        win32_error: 5,
    });
    let mut t = UsbPrintTransport::with_backend(backend.clone());
    t.reconnect_delay_ms = 1;

    t.write_bytes(&[0xA1, 0xA1, 0x04, 0x00]).await.unwrap();
    assert_eq!(*backend.open_count.lock().unwrap(), 2);
    assert_eq!(*backend.closed.lock().unwrap(), vec![100]);
    assert_eq!(backend.written.lock().unwrap().len(), 1);
    assert!(t.is_connected());
}

#[tokio::test]
async fn read_and_device_id_reopen_on_win32_5() {
    let backend = Arc::new(FlakyBackend::new());
    backend.read_results.lock().unwrap().push_back(Err(5));
    backend.read_results.lock().unwrap().push_back(Ok(vec![0x55, 0xAA]));
    backend.dev_id_results.lock().unwrap().push_back(Err(5));
    backend.dev_id_results.lock().unwrap().push_back(Ok("MFG:Canon;MDL:LBP2900;".to_string()));

    let mut t = UsbPrintTransport::with_backend(backend.clone());
    t.reconnect_delay_ms = 1;

    let r = t.read_bytes(64).await.unwrap();
    assert_eq!(r, vec![0x55, 0xAA]);

    let id = t.try_get_device_id().await;
    assert_eq!(id.as_deref(), Some("MFG:Canon;MDL:LBP2900;"));
    assert_eq!(*backend.open_count.lock().unwrap(), 3);
}
