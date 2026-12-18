#![windows_subsystem = "windows"]

mod tray;

use ipp_bridge::{BridgeRuntime, BridgeServerOptions};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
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

fn main() {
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

    // Tray / interactive UI mode
    let first_tray = tray::acquire_single_instance_mutex(w!("Local\\CanonLbp2900RustTray"));
    if !first_tray {
        if !args.tray {
            tray::open_ui_window(probe_port);
        }
        return;
    }

    // If headless Windows service already listens on probe_port (e.g. laptop SYSTEM task),
    // open UI cleanly without trying to bind duplicate HTTP port if launched normally, OR
    // in --tray mode wait silently or show tray controlling the local endpoint.
    let service_already_up = args.port.is_none() && is_port_listening(probe_port);
    if service_already_up {
        if !args.tray {
            tray::open_ui_window(probe_port);
        }
        let running = Arc::new(AtomicBool::new(true));
        let run_exit = Arc::clone(&running);
        let port_copy = probe_port;
        tray::run_tray_loop(
            tray::TrayCallbacks {
                port: probe_port,
                on_test_page: Box::new(move || {
                    std::thread::spawn(move || {
                        let _ = trigger_local_post(port_copy, "/api/testpage");
                    });
                }),
                on_exit: Box::new(move || {
                    run_exit.store(false, Ordering::SeqCst);
                }),
            },
            running,
        );
        return;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let runtime = match rt.block_on(BridgeRuntime::start(BridgeServerOptions {
        data_dir: args.data_dir,
        http_port_override: args.port,
        bind_loopback_only: false,
        enable_discovery: true,
        web_ui_html: Some(WEB_UI_HTML),
        custom_transport: None,
    })) {
        Ok(s) => s,
        Err(_) => {
            if !args.tray {
                tray::open_ui_window(probe_port);
            }
            return;
        }
    };

    let actual_port = runtime.port;
    let queue = Arc::clone(&runtime.queue);
    let runtime = Arc::new(runtime);
    let rt_stop = Arc::clone(&runtime);
    let running = Arc::new(AtomicBool::new(true));
    let run_exit = Arc::clone(&running);

    if !args.tray {
        tray::open_ui_window(actual_port);
    }

    tray::run_tray_loop(
        tray::TrayCallbacks {
            port: actual_port,
            on_test_page: Box::new(move || {
                queue.print_test_page();
            }),
            on_exit: Box::new(move || {
                run_exit.store(false, Ordering::SeqCst);
                rt_stop.trigger_stop();
            }),
        },
        running,
    );

    runtime.trigger_stop();
}

fn trigger_local_post(port: u16, path: &str) -> std::io::Result<()> {
    use std::io::Write;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(800))?;
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes())?;
    Ok(())
}
