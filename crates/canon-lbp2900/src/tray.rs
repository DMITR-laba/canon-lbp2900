use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NIIF_INFO, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, GetWindowLongPtrW, LoadIconW, PostQuitMessage,
    RegisterClassExW, SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage,
    GWLP_USERDATA, IDI_APPLICATION, MF_SEPARATOR, MF_STRING, MSG, TPM_BOTTOMALIGN, TPM_LEFTALIGN,
    WM_APP, WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSEXW,
    WS_OVERLAPPEDWINDOW,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const CMD_OPEN: usize = 1001;
const CMD_TESTPAGE: usize = 1002;
const CMD_EXIT: usize = 1003;
const HOTKEY_OPEN_ID: i32 = 1;
const WM_HOTKEY: u32 = 0x0312;
const VK_P: u32 = 0x50;

static TRAY_HWND: OnceLock<Mutex<isize>> = OnceLock::new();

pub struct TrayCallbacks {
    pub on_open: Box<dyn Fn() + Send + Sync>,
    pub on_test_page: Box<dyn Fn() + Send + Sync>,
    pub on_exit: Box<dyn Fn() + Send + Sync>,
}

pub fn acquire_single_instance_mutex(name: PCWSTR) -> bool {
    unsafe {
        match CreateMutexW(None, false, name) {
            Ok(_) => GetLastError() != ERROR_ALREADY_EXISTS,
            Err(_) => true,
        }
    }
}

fn copy_utf16_into(dst: &mut [u16], text: &str) {
    dst.fill(0);
    let max_len = dst.len().saturating_sub(1);
    for (i, ch) in text.encode_utf16().take(max_len).enumerate() {
        dst[i] = ch;
    }
}

pub fn show_balloon_toast(title: &str, body: &str) {
    let Some(lock) = TRAY_HWND.get() else {
        return;
    };
    let raw = *lock.lock().unwrap();
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut _);
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_INFO,
        dwInfoFlags: NIIF_INFO,
        ..Default::default()
    };
    copy_utf16_into(&mut nid.szInfoTitle, title);
    copy_utf16_into(&mut nid.szInfo, body);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

struct TrayContext {
    callbacks: Arc<TrayCallbacks>,
    running: Arc<AtomicBool>,
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ctx_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const TrayContext;
    if !ctx_ptr.is_null() {
        let ctx = &*ctx_ptr;
        match msg {
            WM_TRAY_CALLBACK => {
                let event = (lparam.0 as u32) & 0xFFFF;
                if event == WM_LBUTTONDBLCLK || event == WM_LBUTTONUP {
                    (ctx.callbacks.on_open)();
                    return LRESULT(0);
                } else if event == WM_RBUTTONUP {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    if let Ok(menu) = CreatePopupMenu() {
                        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, w!("Открыть Canon LBP2900 Studio"));
                        let _ = AppendMenuW(menu, MF_STRING, CMD_TESTPAGE, w!("Пробная страница"));
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, w!("Выход"));
                        let _ = SetForegroundWindow(hwnd);
                        let _ = TrackPopupMenu(
                            menu,
                            TPM_LEFTALIGN | TPM_BOTTOMALIGN,
                            pt.x,
                            pt.y,
                            0,
                            hwnd,
                            None,
                        );
                        let _ = DestroyMenu(menu);
                    }
                    return LRESULT(0);
                }
            }
            WM_HOTKEY => {
                if wparam.0 == HOTKEY_OPEN_ID as usize {
                    (ctx.callbacks.on_open)();
                    return LRESULT(0);
                }
            }
            WM_COMMAND => {
                let cmd = wparam.0 & 0xFFFF;
                match cmd {
                    CMD_OPEN => (ctx.callbacks.on_open)(),
                    CMD_TESTPAGE => (ctx.callbacks.on_test_page)(),
                    CMD_EXIT => {
                        ctx.running.store(false, Ordering::SeqCst);
                        (ctx.callbacks.on_exit)();
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_DESTROY => {
                let nid = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: hwnd,
                    uID: 1,
                    ..Default::default()
                };
                let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
                if let Some(lock) = TRAY_HWND.get() {
                    *lock.lock().unwrap() = 0;
                }
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

pub fn run_tray_loop(callbacks: TrayCallbacks, running: Arc<AtomicBool>) {
    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let class_name = w!("CanonLbp2900RustTrayClass");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let hwnd = match CreateWindowExW(
            Default::default(),
            class_name,
            w!("Canon LBP2900 Tray"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            None,
            None,
            hinstance,
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        };

        let ctx = Box::new(TrayContext {
            callbacks: Arc::new(callbacks),
            running: Arc::clone(&running),
        });
        let ctx_ptr = Box::into_raw(ctx);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);

        let hicon = LoadIconW(hinstance, PCWSTR(1 as *const u16))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default();

        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: hicon,
            ..Default::default()
        };
        copy_utf16_into(&mut nid.szTip, "Canon LBP2900 Studio (GPUI)");
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        let slot = TRAY_HWND.get_or_init(|| Mutex::new(0));
        *slot.lock().unwrap() = hwnd.0 as isize;

        let _ = RegisterHotKey(hwnd, HOTKEY_OPEN_ID, MOD_CONTROL | MOD_ALT, VK_P);

        let mut msg = MSG::default();
        while running.load(Ordering::SeqCst) && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = UnregisterHotKey(hwnd, HOTKEY_OPEN_ID);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        *slot.lock().unwrap() = 0;
        let _ = Box::from_raw(ctx_ptr);
    }
}
