pub mod history;
pub mod ipp;
pub mod jobs;
pub mod logging;
pub mod network;
pub mod raster;
pub mod server;

use capt_core::{default_data_dir, BridgeConfigStore, PrinterTransport};
use history::HistoryStore;
use jobs::JobQueueManager;
use logging::RotatingLogStore;
use network::{
    get_host_network_snapshot, spawn_udp_discovery_service, OfflineSpoolStore, PairingManager,
    RemotePrintRelayService,
};
use server::{build_router, AppState};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use usb_transport::UsbPrintTransport;

pub struct BridgeServerOptions {
    pub data_dir: Option<PathBuf>,
    pub http_port_override: Option<u16>,
    pub bind_loopback_only: bool,
    pub enable_discovery: bool,
    pub web_ui_html: Option<&'static str>,
    pub custom_transport: Option<Arc<dyn PrinterTransport>>,
}

impl Default for BridgeServerOptions {
    fn default() -> Self {
        Self {
            data_dir: None,
            http_port_override: None,
            bind_loopback_only: false,
            enable_discovery: true,
            web_ui_html: None,
            custom_transport: None,
        }
    }
}

pub struct BridgeRuntime {
    pub port: u16,
    pub queue: Arc<JobQueueManager>,
    pub state: Arc<AppState>,
    shutdown: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
    server_task: tokio::task::JoinHandle<()>,
}

impl BridgeRuntime {
    pub async fn start(options: BridgeServerOptions) -> Result<Self, String> {
        let data_dir = options.data_dir.unwrap_or_else(default_data_dir);
        let config_path = data_dir.join("bridge-config.json");
        let spool_dir = data_dir.join("spool");
        let history_store = HistoryStore::new(data_dir.join("print-history.jsonl"));
        let log_store = RotatingLogStore::new(data_dir.join("logs"));
        log_store.info("Starting Canon LBP2900 IPP/HTTP bridge runtime");

        let config_store = Arc::new(BridgeConfigStore::new(Some(&config_path)));
        let cfg = config_store.load();

        let net = get_host_network_snapshot();
        if !net.primary_mac.trim().is_empty() {
            let pm = net.primary_mac;
            let am = net.all_macs;
            config_store.update(|c| {
                c.server.primary_mac = pm;
                c.server.all_macs = am;
            });
        }

        let port = options.http_port_override.unwrap_or(cfg.listen_port).max(1);
        let spool_store = OfflineSpoolStore::new(spool_dir);
        let pairing = PairingManager::new(Arc::clone(&config_store));
        let transport: Arc<dyn PrinterTransport> = options
            .custom_transport
            .unwrap_or_else(|| Arc::new(UsbPrintTransport::new()));
        let queue = JobQueueManager::new(transport, Arc::clone(&config_store));
        queue.attach_stores(Arc::clone(&history_store), Arc::clone(&log_store));
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop_notify = Arc::new(Notify::new());

        let relay = RemotePrintRelayService::new(
            Arc::clone(&config_store),
            Arc::clone(&spool_store),
            Arc::clone(&queue),
            Arc::clone(&shutdown),
        );

        if options.enable_discovery {
            spawn_udp_discovery_service(
                Arc::clone(&config_store),
                Arc::clone(&queue),
                cfg.discovery_port,
                port,
                Arc::clone(&shutdown),
            );
        }

        let http_client = reqwest::Client::builder()
            .no_proxy()
            .timeout(std::time::Duration::from_secs(30))
            .build()
            .map_err(|e| format!("Failed building reqwest client: {e}"))?;

        let state = Arc::new(AppState {
            config_store,
            spool_store,
            pairing,
            queue: Arc::clone(&queue),
            relay,
            history_store,
            log_store,
            http_client,
            port,
            require_bearer_on_loopback_for_testing: false,
            web_ui_html: options.web_ui_html,
            pending_ipp_meta: Mutex::new(HashMap::new()),
            reload_notify: Some(Arc::clone(&stop_notify)),
        });

        let router = build_router(Arc::clone(&state));
        let bind_addr: SocketAddr = if options.bind_loopback_only {
            SocketAddr::from(([127, 0, 0, 1], port))
        } else {
            SocketAddr::from(([0, 0, 0, 0], port))
        };

        let listener = tokio::net::TcpListener::bind(bind_addr)
            .await
            .map_err(|e| format!("Bind failed on {bind_addr}: {e}"))?;
        let actual_port = listener.local_addr().map(|a| a.port()).unwrap_or(port);

        let sn = Arc::clone(&stop_notify);
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>())
                .with_graceful_shutdown(async move {
                    sn.notified().await;
                })
                .await;
        });

        Ok(Self {
            port: actual_port,
            queue,
            state,
            shutdown,
            stop_notify,
            server_task,
        })
    }

    pub async fn wait_until_stopped(self) {
        let _ = self.server_task.await;
    }

    pub fn trigger_stop(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.queue.shutdown();
        self.stop_notify.notify_waiters();
    }
}
