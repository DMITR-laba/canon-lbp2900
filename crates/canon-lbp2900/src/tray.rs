use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetWindowLongPtrW, LoadIconW, PostQuitMessage, RegisterClassExW,
    SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu, TranslateMessage, GetMessageW,
    GWLP_USERDATA, IDI_APPLICATION, MF_SEPARATOR, MF_STRING, MSG, SW_SHOWNORMAL, TPM_BOTTOMALIGN,
    TPM_LEFTALIGN, WM_APP, WM_COMMAND, WM_DESTROY, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WNDCLASSEXW,
    WS_OVERLAPPEDWINDOW,
};

const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
const CMD_OPEN: usize = 1001;
const CMD_TESTPAGE: usize = 1002;
const CMD_EXIT: usize = 1003;

pub struct TrayCallbacks {
    pub port: u16,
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

pub fn open_ui_window(port: u16) {
    let url = format!("http://127.0.0.1:{port}/");
    let edge_paths = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ];
    if let Some(edge) = edge_paths.into_iter().find(|p| Path::new(p).exists()) {
        let app_arg = format!("--app={url}");
        let profile_dir = capt_core::default_data_dir().join("web-profile");
        let _ = std::fs::create_dir_all(&profile_dir);
        let profile_arg = format!("--user-data-dir={}", profile_dir.to_string_lossy());
        if Command::new(edge)
            .args([&app_arg, &profile_arg, "--window-size=1180,780"])
            .spawn()
            .is_ok()
        {
            return;
        }
    }

    let wide_url: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(wide_url.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        );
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
                if event == WM_LBUTTONDBLCLK {
                    open_ui_window(ctx.callbacks.port);
                    return LRESULT(0);
                } else if event == WM_RBUTTONUP {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    if let Ok(menu) = CreatePopupMenu() {
                        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN, w!("Открыть панель управления"));
                        let _ = AppendMenuW(menu, MF_STRING, CMD_TESTPAGE, w!("Пробная страница"));
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                        let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, w!("Выход"));
                        let _ = SetForegroundWindow(hwnd);
                        let _ = TrackPopupMenu(menu, TPM_LEFTALIGN | TPM_BOTTOMALIGN, pt.x, pt.y, 0, hwnd, None);
                        let _ = DestroyMenu(menu);
                    }
                    return LRESULT(0);
                }
            }
            WM_COMMAND => {
                let cmd = wparam.0 & 0xFFFF;
                match cmd {
                    CMD_OPEN => open_ui_window(ctx.callbacks.port),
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
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let app_icon = LoadIconW(hinst, PCWSTR(1 as *const u16))
            .unwrap_or_else(|_| LoadIconW(None, IDI_APPLICATION).unwrap_or_default());
        let class_name = w!("CanonLbp2900RustTrayWindow");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            lpszClassName: class_name,
            hIcon: app_icon,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let hwnd = match CreateWindowExW(
            Default::default(),
            class_name,
            w!("Canon LBP2900"),
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            0,
            0,
            None,
            None,
            hinst,
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        };

        let ctx = Box::new(TrayContext {
            callbacks: Arc::new(callbacks),
            running: Arc::clone(&running),
        });
        let ctx_raw = Box::into_raw(ctx);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_raw as isize);

        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: app_icon,
            ..Default::default()
        };
        let tip: Vec<u16> = "Canon LBP2900 (Rust)".encode_utf16().collect();
        let copy_n = tip.len().min(nid.szTip.len() - 1);
        nid.szTip[..copy_n].copy_from_slice(&tip[..copy_n]);
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        let mut msg = MSG::default();
        while running.load(Ordering::Relaxed) && GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        drop(Box::from_raw(ctx_raw));
    }
}
