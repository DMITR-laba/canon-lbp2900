#![windows_subsystem = "windows"]

mod tray;
mod ui;
mod win_shell;

use canon_view_logic::ThemeMode;
use ipp_bridge::{BridgeRuntime, BridgeServerOptions};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use ui::bridge_client::BridgeClient;
use win_shell::APP_WINDOW_TITLE;
use windows::core::w;

static WEB_UI_HTML: &str = include_str!("../web/index.html");

struct CliArgs {
    data_dir: Option<PathBuf>,
    port: Option<u16>,
    tray: bool,
    headless: bool,
}

fn parse_args() -> CliArgs {
    let mut out = CliArgs {
        data_dir: None,
        port: None,
        tray: false,
        headless: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--tray" => out.tray = true,
            "--headless" => out.headless = true,
            "--data-dir" => {
                if let Some(v) = it.next() {
                    out.data_dir = Some(PathBuf::from(v));
                }
            }
            "--port" => {
                if let Some(v) = it.next() {
                    out.port = v.parse::<u16>().ok();
                }
            }
            _ => {}
        }
    }
    out
}

fn is_port_listening(port: u16) -> bool {
    TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        std::time::Duration::from_millis(200),
    )
    .is_ok()
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        let log_dir = capt_core::default_data_dir().join("logs");
        let _ = std::fs::create_dir_all(&log_dir);
        let path = log_dir.join("panic.log");
        let loc = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let msg = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        let line = format!("{} | {} | {}\n", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0), loc, msg);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            use std::io::Write;
            let _ = f.write_all(line.as_bytes());
        }
    }));
}

fn main() {
    install_panic_hook();
    let args = parse_args();
    let probe_port = args.port.unwrap_or(16310);

    if args.headless {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        rt.block_on(async move {
            let server = match BridgeRuntime::start(BridgeServerOptions {
                data_dir: args.data_dir,
                http_port_override: args.port,
                bind_loopback_only: false,
                enable_discovery: true,
                web_ui_html: Some(WEB_UI_HTML),
                custom_transport: None,
            })
            .await
            {
                Ok(s) => s,
                Err(_) => return,
            };
            server.wait_until_stopped().await;
        });
        return;
    }

    // Dedicated lightweight UI-only child invocation (opened from tray when bridge is running in background)
    if std::env::args().any(|a| a == "--ui-only") {
        if win_shell::activate_existing_window(APP_WINDOW_TITLE) {
            return;
        }
        let bridge = BridgeClient::new(probe_port);
        let initial_theme = ThemeMode::from_str_lossy(
            &capt_core::BridgeConfigStore::new(None).load().ui.theme,
        );
        let quit_only = Arc::new(AtomicBool::new(true));
        ui::run_native_window(bridge, initial_theme, quit_only);
        return;
    }

    // Single-instance check for interactive desktop host
    let first_tray = tray::acquire_single_instance_mutex(w!("Local\\CanonLbp2900RustTray"));
    if !first_tray {
        if !args.tray {
            if !win_shell::activate_existing_window(APP_WINDOW_TITLE) {
                // Existing instance may be in tray without an open window; spawn a standalone UI
                let bridge = BridgeClient::new(probe_port);
                let quit_flag = Arc::new(AtomicBool::new(true));
                ui::run_native_window(bridge, ThemeMode::Dark, quit_flag);
            }
        }
        return;
    }

    let running = Arc::new(AtomicBool::new(true));
    let quit_flag = Arc::new(AtomicBool::new(false));
    let mut actual_port = probe_port;

    let service_already_up = args.port.is_none() && is_port_listening(probe_port);
    let _server_thread = if !service_already_up {
        let (port_tx, port_rx) = std::sync::mpsc::channel();
        let data_dir = args.data_dir.clone();
        let port_override = args.port;
        let run_flag = Arc::clone(&running);
        let handle = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(async move {
                match BridgeRuntime::start(BridgeServerOptions {
                    data_dir,
                    http_port_override: port_override,
                    bind_loopback_only: false,
                    enable_discovery: true,
                    web_ui_html: Some(WEB_UI_HTML),
                    custom_transport: None,
                })
                .await
                {
                    Ok(server) => {
                        let p = server.port;
                        let _ = port_tx.send(Ok(p));
                        while run_flag.load(Ordering::SeqCst) {
                            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                        }
                        server.trigger_stop();
                        server.wait_until_stopped().await;
                    }
                    Err(e) => {
                        let _ = port_tx.send(Err(e));
                    }
                }
            });
        });
        if let Ok(Ok(p)) = port_rx.recv_timeout(std::time::Duration::from_secs(5)) {
            actual_port = p;
        }
        Some(handle)
    } else {
        None
    };

    let bridge = BridgeClient::new(actual_port);
    let open_bridge = Arc::clone(&bridge);
    let test_bridge = Arc::clone(&bridge);
    let run_exit = Arc::clone(&running);
    let quit_exit = Arc::clone(&quit_flag);
    let run_tray = Arc::clone(&running);

    let spawn_ui = move || {
        if win_shell::activate_existing_window(APP_WINDOW_TITLE) {
            return;
        }
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(_) => return,
        };
        let _ = std::process::Command::new(exe)
            .args(["--ui-only", "--port", &actual_port.to_string()])
            .spawn();
    };

    let spawn_ui_cb = spawn_ui.clone();
    std::thread::spawn(move || {
        tray::run_tray_loop(
            tray::TrayCallbacks {
                on_open: Box::new(move || {
                    let _ = &open_bridge;
                    spawn_ui_cb();
                }),
                on_test_page: Box::new(move || {
                    let b = Arc::clone(&test_bridge);
                    std::thread::spawn(move || {
                        let _ = b.print_test_page();
                        tray::show_balloon_toast("Canon LBP2900", "Пробная страница отправлена");
                    });
                }),
                on_exit: Box::new(move || {
                    quit_exit.store(true, Ordering::SeqCst);
                    run_exit.store(false, Ordering::SeqCst);
                    std::process::exit(0);
                }),
            },
            run_tray,
        );
    });

    if args.tray {
        while running.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(400));
        }
        return;
    }

    let initial_theme = ThemeMode::from_str_lossy(
        &capt_core::BridgeConfigStore::new(None).load().ui.theme,
    );
    ui::run_native_window(bridge, initial_theme, quit_flag);
    running.store(false, Ordering::SeqCst);
}
