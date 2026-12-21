use crate::history::{DailyCount, HistoryStore};
use crate::ipp::{
    build_empty_ok_response, build_get_printer_attributes_response, build_job_response, ipp_op,
    parse_ipp_request,
};
use crate::jobs::JobQueueManager;
use crate::logging::RotatingLogStore;
use crate::network::{
    build_server_base_url, discover_servers_udp, get_host_network_snapshot, OfflineSpoolStore,
    PairingManager, RemotePrintRelayService,
};
use crate::raster::cm1g::{build_cg8_container, render_test_page_cg8};
use crate::raster::UniversalDocumentRenderer;
use axum::body::Bytes;
use axum::extract::{ConnectInfo, DefaultBodyLimit, Multipart, Path, Query, Request, State};
use axum::http::{header, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use capt_core::{
    default_data_dir, machine_name, render_qr_svg, BridgeConfig, BridgeConfigStore, BridgeRole,
    PageRangeHelper, PairedServerConfig, PaperFormat, PrintPageData, PrintProfile,
    PrinterHealthState, RasterProcessor,
};
use chrono::Utc;
use serde::{Deserialize, Deserializer, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

#[derive(Clone)]
pub struct PendingIppJobMeta {
    pub copies: i32,
    pub page_ranges: Vec<(i32, i32)>,
    pub media: Option<String>,
}

pub struct AppState {
    pub config_store: Arc<BridgeConfigStore>,
    pub spool_store: Arc<OfflineSpoolStore>,
    pub pairing: Arc<PairingManager>,
    pub queue: Arc<JobQueueManager>,
    pub relay: Arc<RemotePrintRelayService>,
    pub history_store: Arc<HistoryStore>,
    pub log_store: Arc<RotatingLogStore>,
    pub http_client: reqwest::Client,
    pub port: u16,
    pub require_bearer_on_loopback_for_testing: bool,
    pub web_ui_html: Option<&'static str>,
    pub pending_ipp_meta: Mutex<HashMap<i32, PendingIppJobMeta>>,
    pub reload_notify: Option<Arc<Notify>>,
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let protected = Router::new()
        .route("/ipp/print", post(post_ipp_print))
        .route("/api/status", get(get_status))
        .route("/api/jobs", get(get_jobs))
        .route("/api/profile", post(post_profile))
        .route("/api/testpage", post(post_testpage))
        .route("/api/cleanfuser", post(post_cleanfuser))
        .route("/api/duplex/continue", post(post_duplex_continue))
        .route("/api/jobs/:id/cancel", post(post_cancel_job))
        .route("/api/jobs/:id/reprint", post(post_reprint_job))
        .route("/api/jobs/:id/reprint-last-page", post(post_reprint_last_page))
        .route("/api/toner/reset", post(post_toner_reset))
        .route("/api/quickprint", post(post_quickprint))
        .route("/api/quickprint-file", post(post_quickprint_file))
        .route("/api/quickprint-batch", post(post_quickprint_batch))
        .route("/api/preview-capt", post(post_preview_capt))
        .route("/api/wifi/ping", get(get_wifi_ping))
        .route("/api/wifi/pair", post(post_wifi_pair))
        .route("/api/wifi/config", get(get_wifi_config).post(post_wifi_config))
        .route("/api/wifi/pin", post(post_wifi_pin))
        .route("/api/wifi/clients", get(get_wifi_clients))
        .route("/api/wifi/clients/:client_id/revoke", post(post_revoke_client))
        .route("/api/wifi/discover", post(post_wifi_discover))
        .route("/api/wifi/connect", post(post_wifi_connect))
        .route("/api/wifi/disconnect", post(post_wifi_disconnect))
        .route("/api/wifi/wol-test", post(post_wifi_wol_test))
        .route("/api/wifi/spool/flush", post(post_wifi_spool_flush))
        .route("/api/wifi/qr", get(get_wifi_qr))
        .route("/api/wifi/qr-info", get(get_wifi_qr_info))
        .route("/api/wifi/remote-url", post(post_wifi_remote_url))
        .route("/api/wifi/tailscale", post(post_wifi_tailscale))
        .route("/api/wifi/remote-pin", post(post_wifi_remote_pin))
        .route("/api/update/config", get(get_update_config).post(post_update_config))
        .route("/api/update/check", get(get_update_check))
        .route("/api/update/apply", post(post_update_apply))
        .route("/api/history", get(get_history))
        .route("/api/logs", get(get_logs))
        .route("/api/ui/prefs", get(get_ui_prefs).post(post_ui_prefs))
        .route("/api/remote/jobs", post(post_remote_jobs))
        .route("/api/remote/batch", post(post_remote_batch))
        .layer(middleware::from_fn_with_state(Arc::clone(&state), wifi_auth_middleware))
        .layer(DefaultBodyLimit::max(200 * 1024 * 1024))
        .with_state(Arc::clone(&state));

    let public = Router::new()
        .route("/", get(get_apk_download_landing))
        .route("/connect", get(get_connect_page))
        .route("/download/android.apk", get(get_download_android_apk))
        .route("/api/app/version", get(get_app_version))
        .with_state(state);

    public.merge(protected)
}

fn should_print_locally(cfg: &BridgeConfig, queue: &JobQueueManager) -> bool {
    if cfg.role != BridgeRole::WifiClient {
        return true;
    }
    if cfg.client.paired_server.is_none() && queue.is_usb_connected() {
        return true;
    }
    if let Some(ref ps) = cfg.client.paired_server {
        if ps.instance_id.eq_ignore_ascii_case(&cfg.server.instance_id) {
            return true;
        }
    }
    false
}

fn is_loopback_peer(ip: IpAddr, local_ips: &[std::net::Ipv4Addr]) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || local_ips.contains(&v4),
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return true;
            }
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return mapped.is_loopback() || local_ips.contains(&mapped);
            }
            false
        }
    }
}

pub fn is_local_request(
    peer_ip: Option<IpAddr>,
    headers: &axum::http::HeaderMap,
    local_ips: &[std::net::Ipv4Addr],
) -> bool {
    if let Some(ip) = peer_ip {
        if !is_loopback_peer(ip, local_ips) {
            return false;
        }
    }
    for h in [
        "x-forwarded-for",
        "x-forwarded-host",
        "x-forwarded-proto",
        "x-real-ip",
        "forwarded",
        "cf-connecting-ip",
    ] {
        if headers.contains_key(h) {
            return false;
        }
    }
    if let Some(host_val) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) {
        let h = host_val.trim();
        let bare = if let Some(rest) = h.strip_prefix('[') {
            rest.split(']').next().unwrap_or("")
        } else {
            h.split(':').next().unwrap_or("")
        };
        if bare.eq_ignore_ascii_case("localhost") || bare == "127.0.0.1" || bare == "::1" {
            return true;
        }
        if let Ok(v4) = bare.parse::<std::net::Ipv4Addr>() {
            return v4.is_loopback() || local_ips.contains(&v4);
        }
        return false;
    }
    true
}

fn is_local_only_endpoint(path: &str, method: &Method) -> bool {
    let low = path.to_ascii_lowercase();
    low == "/api/wifi/pin"
        || low.starts_with("/api/wifi/pin/")
        || low.starts_with("/api/wifi/clients")
        || (low == "/api/wifi/config" && method == Method::POST)
        || matches!(
            low.as_str(),
            "/api/wifi/discover"
                | "/api/wifi/connect"
                | "/api/wifi/disconnect"
                | "/api/wifi/wol-test"
                | "/api/wifi/spool/flush"
                | "/api/wifi/qr"
                | "/api/wifi/qr-info"
                | "/api/wifi/remote-url"
                | "/api/wifi/tailscale"
                | "/api/update/config"
                | "/api/update/check"
                | "/api/update/apply"
                | "/api/logs"
                | "/api/ui/prefs"
        )
}

async fn wifi_auth_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    let net = get_host_network_snapshot();
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip());
    let is_local = is_local_request(peer_ip, req.headers(), &net.local_ips);

    let cfg = state.config_store.load();
    if cfg.role != BridgeRole::WifiServer {
        if !is_local {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "Доступ разрешён только с локального компьютера." })),
            )
                .into_response();
        }
        return next.run(req).await;
    }

    if path.eq_ignore_ascii_case("/api/wifi/ping") || path.eq_ignore_ascii_case("/api/wifi/pair") {
        return next.run(req).await;
    }

    if is_local_only_endpoint(&path, &method) {
        if !is_local {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "error": "Этот метод доступен только локально на компьютере с принтером." })),
            )
                .into_response();
        }
        return next.run(req).await;
    }

    if is_local && !state.require_bearer_on_loopback_for_testing {
        return next.run(req).await;
    }

    let auth = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let raw_token = if auth.len() >= 7 && auth[..7].eq_ignore_ascii_case("Bearer ") {
        auth[7..].trim()
    } else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Требуется Bearer-токен для доступа по Wi-Fi." })),
        )
            .into_response();
    };

    if !state.pairing.validate_bearer_token(raw_token) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Недействительный или отозванный Bearer-токен." })),
        )
            .into_response();
    }

    next.run(req).await
}

pub fn render_apk_download_only_html() -> String {
    format!(
        r#"<!doctype html>
<html lang="ru">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
  <title>Canon LBP2900 Mobile — Скачать APK</title>
  <style>
    :root {{ color-scheme: dark; }}
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{
      min-height: 100vh;
      font-family: "Segoe UI Variable", -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
      background: radial-gradient(760px 420px at 50% 0%, rgba(59,130,246,0.16), transparent 60%), #111216;
      color: #f3f3f5;
      display: flex;
      align-items: center;
      justify-content: center;
      padding: 20px;
    }}
    .card {{
      width: 100%;
      max-width: 400px;
      background: #1b1d23;
      border: 1px solid rgba(255,255,255,0.10);
      border-radius: 20px;
      padding: 26px 22px;
      box-shadow: 0 24px 60px rgba(0,0,0,0.55);
      text-align: center;
    }}
    .logo {{
      width: 48px;
      height: 48px;
      border-radius: 14px;
      background: linear-gradient(145deg, #3b82f6, #1d4ed8);
      color: #ffffff;
      font-weight: 800;
      font-size: 24px;
      display: inline-grid;
      place-items: center;
      margin-bottom: 14px;
      box-shadow: 0 10px 24px rgba(59,130,246,0.34);
    }}
    h1 {{ font-size: 21px; font-weight: 700; letter-spacing: -0.015em; margin-bottom: 6px; }}
    .ver {{
      display: inline-block;
      font-size: 11.5px;
      font-weight: 600;
      padding: 3px 10px;
      border-radius: 999px;
      background: rgba(59,130,246,0.16);
      color: #60a5fa;
      margin-bottom: 12px;
    }}
    .sub {{ font-size: 13.5px; color: #a2a7b2; line-height: 1.48; margin-bottom: 20px; }}
    .btn {{
      display: block;
      width: 100%;
      padding: 13px 16px;
      border-radius: 12px;
      background: #3b82f6;
      color: #ffffff;
      text-decoration: none;
      font-size: 14.5px;
      font-weight: 700;
      box-shadow: 0 6px 18px rgba(59,130,246,0.32);
    }}
    .btn:active {{ transform: scale(0.98); }}
    .note {{ font-size: 12px; color: #707684; line-height: 1.45; margin-top: 14px; }}
  </style>
</head>
<body>
  <div class="card">
    <div class="logo">C</div>
    <h1>Canon LBP2900 Mobile</h1>
    <div class="ver">Android APK · v{ver}</div>
    <p class="sub">Приложение для быстрой печати PDF и фото с телефона на принтер Canon LBP2900.</p>
    <a class="btn" href="/download/android.apk" download="CanonLbp2900-Mobile.apk">Скачать CanonLbp2900-Mobile.apk</a>
    <p class="note">После установки отсканируйте умный QR-код в Canon LBP2900 Studio на ПК — подключение выполнится автоматически.</p>
  </div>
</body>
</html>"#,
        ver = CURRENT_ANDROID_VERSION_NAME
    )
}

async fn get_apk_download_landing() -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Html(render_apk_download_only_html()),
    )
}

async fn post_ipp_print(State(state): State<Arc<AppState>>, body: Bytes) -> impl IntoResponse {
    let Ok(ipp) = parse_ipp_request(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let printer_uri = format!("http://127.0.0.1:{}/ipp/print", state.port.max(1));
    let cfg = state.config_store.load();

    let resp_bytes = match ipp.operation_id {
        ipp_op::GET_PRINTER_ATTRIBUTES => {
            let local = should_print_locally(&cfg, &state.queue);
            let st = if !local {
                3
            } else {
                state.queue.to_ipp_printer_state()
            };
            let reasons = if local {
                state.queue.to_ipp_state_reasons().to_string()
            } else if state.relay.latest_status().server_online {
                "none".to_string()
            } else {
                "offline".to_string()
            };
            build_get_printer_attributes_response(
                ipp.version_major,
                ipp.version_minor,
                ipp.request_id,
                &printer_uri,
                st,
                &reasons,
            )
        }
        ipp_op::VALIDATE_JOB => build_empty_ok_response(ipp.version_major, ipp.version_minor, ipp.request_id, 0),
        ipp_op::CREATE_JOB => {
            let job_name = ipp
                .string_attributes
                .get("job-name")
                .cloned()
                .unwrap_or_else(|| "Документ Windows".to_string());
            let copies = ipp.int_attributes.get("copies").copied().unwrap_or(1).clamp(1, 99);
            let media = ipp.string_attributes.get("media").cloned();
            let range_expr = format_page_ranges(&ipp.page_ranges);
            let jid = state.queue.create_pending_job(
                job_name,
                copies,
                if range_expr.is_empty() { None } else { Some(range_expr) },
                None,
                false,
                None,
            );
            state.pending_ipp_meta.lock().unwrap().insert(
                jid,
                PendingIppJobMeta {
                    copies,
                    page_ranges: ipp.page_ranges.clone(),
                    media,
                },
            );
            build_job_response(
                ipp.version_major,
                ipp.version_minor,
                ipp.request_id,
                jid,
                3,
                &printer_uri,
            )
        }
        ipp_op::PRINT_JOB | ipp_op::SEND_DOCUMENT => {
            let job_name = ipp
                .string_attributes
                .get("job-name")
                .cloned()
                .unwrap_or_else(|| "Документ Windows".to_string());
            let existing_jid = ipp.int_attributes.get("job-id").copied();
            let mut copies = ipp.int_attributes.get("copies").copied().unwrap_or(1).clamp(1, 99);
            let mut ranges = ipp.page_ranges.clone();
            let mut media = ipp.string_attributes.get("media").cloned();
            if let Some(jid) = existing_jid {
                if let Some(meta) = state.pending_ipp_meta.lock().unwrap().remove(&jid) {
                    if copies == 1 && meta.copies > 1 {
                        copies = meta.copies;
                    }
                    if ranges.is_empty() && !meta.page_ranges.is_empty() {
                        ranges = meta.page_ranges;
                    }
                    if media.is_none() {
                        media = meta.media;
                    }
                }
            }
            let mut profile = state.queue.current_profile();
            if let Some(ref m) = media {
                if !m.trim().is_empty() {
                    profile.paper = PaperFormat::from_ipp_media(Some(m));
                }
            }
            let range_expr = format_page_ranges(&ranges);
            let range_opt = if range_expr.trim().is_empty() {
                None
            } else {
                Some(range_expr)
            };
            let doc_fmt = ipp.string_attributes.get("document-format").cloned();

            if !should_print_locally(&cfg, &state.queue) {
                let rec = state
                    .relay
                    .enqueue_remote_print(
                        job_name.clone(),
                        ipp.document_payload,
                        Some(job_name),
                        doc_fmt,
                        media,
                        copies,
                        range_opt,
                        Some(profile),
                    )
                    .await;
                build_job_response(
                    ipp.version_major,
                    ipp.version_minor,
                    ipp.request_id,
                    rec.id,
                    5,
                    &printer_uri,
                )
            } else {
                let pages = match UniversalDocumentRenderer::render_async(
                    &ipp.document_payload,
                    &profile,
                    doc_fmt.as_deref(),
                    Some(&job_name),
                    &ranges,
                    copies,
                )
                .await
                {
                    Ok(p) => p,
                    Err(_) => {
                        let err = build_empty_ok_response(
                            ipp.version_major,
                            ipp.version_minor,
                            ipp.request_id,
                            0x040A,
                        );
                        return ([(header::CONTENT_TYPE, "application/ipp")], err).into_response();
                    }
                };
                let rec = state.queue.enqueue_pages(
                    job_name,
                    pages,
                    Some(profile.manual_duplex),
                    existing_jid,
                    copies,
                    range_opt,
                    None,
                );
                build_job_response(
                    ipp.version_major,
                    ipp.version_minor,
                    ipp.request_id,
                    rec.id,
                    5,
                    &printer_uri,
                )
            }
        }
        ipp_op::GET_JOB_ATTRIBUTES => {
            let jid = ipp.int_attributes.get("job-id").copied().unwrap_or(1);
            let job_state = match state.queue.get_job(jid).map(|j| j.status) {
                Some(ref s) if s == "Completed" => 9,
                Some(ref s) if s == "Cancelled" => 7,
                Some(ref s) if s == "Printing" => 5,
                _ => 3,
            };
            build_job_response(
                ipp.version_major,
                ipp.version_minor,
                ipp.request_id,
                jid,
                job_state,
                &printer_uri,
            )
        }
        ipp_op::CANCEL_JOB => {
            let jid = ipp.int_attributes.get("job-id").copied().unwrap_or(1);
            if !should_print_locally(&cfg, &state.queue) {
                state.relay.cancel_job(jid).await;
            } else {
                state.queue.cancel_job(jid);
            }
            build_empty_ok_response(ipp.version_major, ipp.version_minor, ipp.request_id, 0)
        }
        _ => build_empty_ok_response(ipp.version_major, ipp.version_minor, ipp.request_id, 0),
    };

    ([(header::CONTENT_TYPE, "application/ipp")], resp_bytes).into_response()
}

async fn get_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.config_store.load();
    let net = get_host_network_snapshot();
    let local_ts_ip = net.tailscale_ip.map(|ip| ip.to_string()).unwrap_or_default();
    if !should_print_locally(&cfg, &state.queue) {
        let st = state.relay.latest_status();
        let health = if st.server_online {
            st.remote_health.to_string()
        } else {
            PrinterHealthState::Disconnected.to_string()
        };
        let remote_url = cfg
            .client
            .paired_server
            .as_ref()
            .map(|ps| {
                if !ps.remote_url.trim().is_empty() {
                    ps.remote_url.clone()
                } else {
                    ps.tailscale_address.clone()
                }
            })
            .unwrap_or_default();
        return Json(serde_json::json!({
            "health": health,
            "message": st.remote_status_message,
            "deviceId": state.queue.device_id(),
            "pagesToday": st.remote_pages_printed_today,
            "pagesSession": state.queue.pages_session(),
            "lastPoll": st.last_checked_utc,
            "profile": state.queue.current_profile(),
            "role": format!("{:?}", cfg.role),
            "hostName": machine_name(),
            "macAddress": net.primary_mac,
            "tailscaleIp": local_ts_ip,
            "remoteTailscaleAddress": remote_url,
            "remoteUrl": remote_url,
            "serverOnline": st.server_online,
            "bufferedCount": st.buffered_count,
            "remoteHostName": st.remote_host_name,
            "remoteIp": st.remote_ip,
            "tonerRemainingPercent": st.toner_remaining_percent,
            "tonerRemainingPages": st.toner_remaining_pages,
            "tonerPhysicalPages": st.toner_physical_pages
        }));
    }

    let (pct, rem_pages, phys_pages) = state.queue.toner_stats();
    let host_name = if cfg.server.display_name.trim().is_empty() {
        machine_name()
    } else {
        cfg.server.display_name
    };
    let mac = if cfg.server.primary_mac.trim().is_empty() {
        net.primary_mac
    } else {
        cfg.server.primary_mac
    };
    Json(serde_json::json!({
        "health": state.queue.current_health().to_string(),
        "message": state.queue.status_message(),
        "deviceId": state.queue.device_id(),
        "pagesToday": state.queue.pages_today(),
        "pagesSession": state.queue.pages_session(),
        "lastPoll": state.queue.last_poll(),
        "profile": state.queue.current_profile(),
        "role": format!("{:?}", cfg.role),
        "hostName": host_name,
        "macAddress": mac,
        "tailscaleIp": local_ts_ip,
        "remoteTailscaleAddress": cfg.server.public_url,
        "remoteUrl": cfg.server.public_url,
        "serverOnline": true,
        "bufferedCount": 0,
        "remoteHostName": "",
        "remoteIp": net.primary_ip.map(|ip| ip.to_string()).unwrap_or_default(),
        "tonerRemainingPercent": pct,
        "tonerRemainingPages": rem_pages,
        "tonerPhysicalPages": phys_pages
    }))
}

async fn get_jobs(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(state.queue.get_all_jobs())
}

async fn post_profile(
    State(state): State<Arc<AppState>>,
    Json(mut profile): Json<PrintProfile>,
) -> impl IntoResponse {
    profile.paper.recompute_derived();
    let saved = state.queue.set_current_profile(profile);
    Json(saved)
}

async fn post_testpage(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.config_store.load();
    if !should_print_locally(&cfg, &state.queue) {
        let profile = state.queue.current_profile();
        let cg8 = render_test_page_cg8(&profile.paper, &profile);
        state
            .relay
            .enqueue_remote_print(
                "Тестовая страница Canon LBP2900 (Wi-Fi)".to_string(),
                cg8,
                Some("testpage.cg8".to_string()),
                Some("application/octet-stream".to_string()),
                None,
                1,
                None,
                Some(profile),
            )
            .await;
        return StatusCode::OK.into_response();
    }
    state.queue.print_test_page();
    StatusCode::OK.into_response()
}

async fn post_cleanfuser(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    match state.queue.clean_fuser().await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn post_duplex_continue(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.config_store.load();
    if !should_print_locally(&cfg, &state.queue) {
        state.relay.continue_manual_duplex().await;
    } else {
        state.queue.continue_manual_duplex();
    }
    StatusCode::OK
}

async fn post_cancel_job(State(state): State<Arc<AppState>>, Path(id): Path<i32>) -> impl IntoResponse {
    let cfg = state.config_store.load();
    let ok = if !should_print_locally(&cfg, &state.queue) {
        state.relay.cancel_job(id).await
    } else {
        state.queue.cancel_job(id)
    };
    if ok { StatusCode::OK } else { StatusCode::NOT_FOUND }
}

async fn post_reprint_job(State(state): State<Arc<AppState>>, Path(id): Path<i32>) -> impl IntoResponse {
    let cfg = state.config_store.load();
    if !should_print_locally(&cfg, &state.queue) {
        return if state.relay.reprint_job(id).await {
            StatusCode::OK.into_response()
        } else {
            StatusCode::NOT_FOUND.into_response()
        };
    }
    match state.queue.reprint_job(id) {
        Some(j) => Json(serde_json::json!({ "id": j.id, "status": j.status })).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn post_reprint_last_page(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i32>,
) -> impl IntoResponse {
    let cfg = state.config_store.load();
    if !should_print_locally(&cfg, &state.queue) {
        return if state.relay.reprint_last_page(id).await {
            StatusCode::OK.into_response()
        } else {
            StatusCode::NOT_FOUND.into_response()
        };
    }
    match state.queue.reprint_last_page(id) {
        Some(j) => Json(serde_json::json!({ "id": j.id, "status": j.status })).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn post_toner_reset(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.config_store.load();
    if !should_print_locally(&cfg, &state.queue) {
        state.relay.reset_remote_toner().await;
    }
    state.queue.reset_toner();
    Json(serde_json::json!({
        "tonerRemainingPercent": 100,
        "tonerRemainingPages": 2000
    }))
}

fn de_bytes_b64_or_vec<'de, D>(d: D) -> Result<Vec<u8>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum ByteOrStr {
        Str(String),
        Vec(Vec<u8>),
    }
    match ByteOrStr::deserialize(d)? {
        ByteOrStr::Str(s) => base64::engine::general_purpose::STANDARD
            .decode(s.trim())
            .map_err(serde::de::Error::custom),
        ByteOrStr::Vec(v) => Ok(v),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuickPrintRequest {
    file_name: Option<String>,
    width: i32,
    height: i32,
    #[serde(deserialize_with = "de_bytes_b64_or_vec")]
    gray8_pixels: Vec<u8>,
    #[serde(default = "default_one")]
    copies: i32,
    page_ranges: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuickPrintFileRequest {
    file_name: Option<String>,
    #[serde(deserialize_with = "de_bytes_b64_or_vec")]
    file_bytes: Vec<u8>,
    #[serde(default = "default_one")]
    copies: i32,
    page_ranges: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuickPrintBatchRequest {
    job_name: Option<String>,
    files: Vec<QuickPrintFileRequest>,
    #[serde(default = "default_one")]
    copies: i32,
    page_ranges: Option<String>,
}

fn default_one() -> i32 {
    1
}

async fn post_quickprint(
    State(state): State<Arc<AppState>>,
    Json(req): Json<QuickPrintRequest>,
) -> impl IntoResponse {
    let copies = req.copies.clamp(1, 99);
    let cfg = state.config_store.load();
    let prof = state.queue.current_profile();
    if !should_print_locally(&cfg, &state.queue) {
        let payload = build_cg8_container(req.width, req.height, &req.gray8_pixels);
        let j = state
            .relay
            .enqueue_remote_print(
                req.file_name.clone().unwrap_or_else(|| "QuickPrint".to_string()),
                payload,
                Some(format!("{}.cg8", req.file_name.as_deref().unwrap_or("quickprint"))),
                Some("application/octet-stream".to_string()),
                None,
                copies,
                req.page_ranges,
                Some(prof),
            )
            .await;
        return Json(serde_json::json!({ "id": j.id, "status": j.status })).into_response();
    }

    let mono = RasterProcessor::gray8_to_mono1bpp(
        &req.gray8_pixels,
        req.width.max(1) as usize,
        req.height.max(1) as usize,
        prof.paper.printable_width_px() as usize,
        prof.paper.printable_height_px() as usize,
        prof.dithering,
        prof.threshold,
        prof.toner_save,
    );
    let page = PrintPageData {
        mono_1bpp: Arc::new(mono),
        line_size_bytes: prof.paper.printable_width_bytes(),
        line_count: prof.paper.printable_height_px(),
    };
    let pages = PageRangeHelper::expand_copies(vec![page], copies);
    let j = state.queue.enqueue_pages(
        req.file_name.unwrap_or_else(|| "QuickPrint".to_string()),
        pages,
        None,
        None,
        copies,
        req.page_ranges,
        None,
    );
    Json(serde_json::json!({ "id": j.id, "status": j.status })).into_response()
}

async fn post_quickprint_file(
    State(state): State<Arc<AppState>>,
    Json(req): Json<QuickPrintFileRequest>,
) -> impl IntoResponse {
    let copies = req.copies.clamp(1, 99);
    let ranges = match PageRangeHelper::try_parse(req.page_ranges.as_deref()) {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    };
    let cfg = state.config_store.load();
    if !should_print_locally(&cfg, &state.queue) {
        let j = state
            .relay
            .enqueue_remote_print(
                req.file_name.clone().unwrap_or_else(|| "QuickPrint".to_string()),
                req.file_bytes,
                req.file_name,
                None,
                None,
                copies,
                req.page_ranges,
                Some(state.queue.current_profile()),
            )
            .await;
        return Json(serde_json::json!({ "id": j.id, "status": j.status })).into_response();
    }

    let prof = state.queue.current_profile();
    let pages = match UniversalDocumentRenderer::render_async(
        &req.file_bytes,
        &prof,
        None,
        req.file_name.as_deref(),
        &ranges,
        copies,
    )
    .await
    {
        Ok(p) => p,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    };
    let j = state.queue.enqueue_pages(
        req.file_name.unwrap_or_else(|| "QuickPrint".to_string()),
        pages,
        None,
        None,
        copies,
        req.page_ranges,
        None,
    );
    Json(serde_json::json!({ "id": j.id, "status": j.status })).into_response()
}

async fn post_quickprint_batch(
    State(state): State<Arc<AppState>>,
    Json(req): Json<QuickPrintBatchRequest>,
) -> impl IntoResponse {
    if req.files.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Список файлов пуст." })),
        )
            .into_response();
    }
    let copies = req.copies.clamp(1, 99);
    let parsed_ranges = match PageRangeHelper::try_parse(req.page_ranges.as_deref()) {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    };

    let job_name = req
        .job_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            if req.files.len() == 1 {
                req.files[0]
                    .file_name
                    .clone()
                    .unwrap_or_else(|| "QuickPrint".to_string())
            } else {
                format!("Пакет ({} файл.)", req.files.len())
            }
        });

    let cfg = state.config_store.load();
    if !should_print_locally(&cfg, &state.queue) {
        if req.files.len() == 1 {
            let f = req.files.into_iter().next().unwrap();
            let j = state
                .relay
                .enqueue_remote_print(
                    job_name,
                    f.file_bytes,
                    f.file_name,
                    None,
                    None,
                    copies,
                    req.page_ranges,
                    Some(state.queue.current_profile()),
                )
                .await;
            return Json(serde_json::json!({ "id": j.id, "status": j.status })).into_response();
        }
        let mut last = None;
        for f in req.files {
            last = Some(
                state
                    .relay
                    .enqueue_remote_print(
                        f.file_name.clone().unwrap_or_else(|| job_name.clone()),
                        f.file_bytes,
                        f.file_name,
                        None,
                        None,
                        copies,
                        req.page_ranges.clone(),
                        Some(state.queue.current_profile()),
                    )
                    .await,
            );
        }
        let (id, st) = last
            .map(|j| (j.id, j.status))
            .unwrap_or((0, "BufferedOffline".to_string()));
        return Json(serde_json::json!({ "id": id, "status": st })).into_response();
    }

    let prof = state.queue.current_profile();
    let mut per_file = prof.clone();
    per_file.n_up = 1;
    let mut combined = Vec::new();
    for f in req.files {
        match UniversalDocumentRenderer::render_async(
            &f.file_bytes,
            &per_file,
            None,
            f.file_name.as_deref(),
            &[],
            1,
        )
        .await
        {
            Ok(p) => combined.extend(p),
            Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
        }
    }
    if !parsed_ranges.is_empty() {
        combined = PageRangeHelper::filter_pages(combined, &parsed_ranges);
    }
    if prof.n_up == 2 || prof.n_up == 4 {
        combined = RasterProcessor::apply_n_up_layout(combined, prof.n_up, &prof.paper);
    }
    combined = PageRangeHelper::expand_copies(combined, copies);
    let j = state.queue.enqueue_pages(job_name, combined, None, None, copies, req.page_ranges, None);
    Json(serde_json::json!({ "id": j.id, "status": j.status })).into_response()
}

async fn get_wifi_ping(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.config_store.load();
    let host = if cfg.server.display_name.trim().is_empty() {
        machine_name()
    } else {
        cfg.server.display_name
    };
    Json(serde_json::json!({
        "ok": true,
        "instanceId": cfg.server.instance_id,
        "hostName": host,
        "printerHealth": state.queue.current_health().to_string(),
        "statusMessage": state.queue.status_message()
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WifiPairRequest {
    pin: String,
    client_id: Option<String>,
    client_name: Option<String>,
}

async fn post_wifi_pair(
    State(state): State<Arc<AppState>>,
    Json(req): Json<WifiPairRequest>,
) -> impl IntoResponse {
    let token = match state.pairing.try_pair(
        &req.pin,
        req.client_id.as_deref(),
        req.client_name.as_deref(),
    ) {
        Ok(t) => t,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    };
    let cfg = state.config_store.load();
    let net = get_host_network_snapshot();
    Json(serde_json::json!({
        "token": token,
        "instanceId": cfg.server.instance_id,
        "hostName": cfg.server.display_name,
        "port": cfg.listen_port,
        "remoteUrl": cfg.server.public_url,
        "tailscaleIp": net.tailscale_ip.map(|ip| ip.to_string()).unwrap_or_default(),
        "macAddress": if cfg.server.primary_mac.trim().is_empty() { net.primary_mac } else { cfg.server.primary_mac },
        "allMacs": if cfg.server.all_macs.is_empty() { net.all_macs } else { cfg.server.all_macs }
    }))
    .into_response()
}

async fn get_wifi_config(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.config_store.load();
    let net = get_host_network_snapshot();
    let active_pin = state.pairing.get_active_pin();
    let primary_mac = if cfg.server.primary_mac.trim().is_empty() {
        net.primary_mac
    } else {
        cfg.server.primary_mac.clone()
    };
    let paired_server = cfg.client.paired_server.as_ref().map(|ps| {
        serde_json::json!({
            "instanceId": ps.instance_id,
            "hostName": ps.host_name,
            "lastKnownIp": ps.last_known_ip,
            "remoteUrl": ps.remote_url,
            "tailscaleAddress": ps.tailscale_address,
            "port": ps.port,
            "macAddress": ps.mac_address,
            "pairedAtUtc": ps.paired_at_utc
        })
    });
    Json(serde_json::json!({
        "role": format!("{:?}", cfg.role),
        "listenPort": cfg.listen_port,
        "discoveryPort": cfg.discovery_port,
        "server": {
            "instanceId": cfg.server.instance_id,
            "displayName": cfg.server.display_name,
            "primaryMac": primary_mac,
            "allMacs": if cfg.server.all_macs.is_empty() { net.all_macs } else { cfg.server.all_macs },
            "localIp": net.primary_ip.map(|i| i.to_string()).unwrap_or_default(),
            "publicUrl": cfg.server.public_url,
            "tailscaleIp": net.tailscale_ip.map(|i| i.to_string()).unwrap_or_default(),
            "pairedClientsCount": cfg.server.paired_clients.len(),
            "activePin": active_pin.as_ref().map(|p| &p.pin),
            "activePinTtlSeconds": active_pin.as_ref().map(|p| p.ttl_seconds).unwrap_or(0)
        },
        "client": {
            "pairedServer": paired_server,
            "lastEnteredIp": cfg.client.last_entered_ip,
            "wol": cfg.client.wol,
            "offlineSpool": cfg.client.offline_spool
        }
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WifiConfigUpdateRequest {
    role: BridgeRole,
    listen_port: Option<u16>,
    discovery_port: Option<u16>,
    display_name: Option<String>,
    wol_enabled: Option<bool>,
    wake_wait_seconds: Option<i32>,
    last_entered_ip: Option<String>,
}

async fn post_wifi_config(
    State(state): State<Arc<AppState>>,
    Json(req): Json<WifiConfigUpdateRequest>,
) -> impl IntoResponse {
    let mut need_reload = false;
    let updated = state.config_store.update(|cfg| {
        cfg.role = req.role;
        if let Some(lp) = req.listen_port {
            if lp > 0 && lp != cfg.listen_port {
                cfg.listen_port = lp;
                need_reload = true;
            }
        }
        if let Some(dp) = req.discovery_port {
            if dp > 0 && dp != cfg.discovery_port {
                cfg.discovery_port = dp;
                need_reload = true;
            }
        }
        if let Some(ref dn) = req.display_name {
            if !dn.trim().is_empty() {
                cfg.server.display_name = dn.trim().to_string();
            }
        }
        if let Some(w) = req.wol_enabled {
            cfg.client.wol.enabled = w;
        }
        if let Some(ws) = req.wake_wait_seconds {
            cfg.client.wol.wake_wait_seconds = ws.clamp(1, 120);
        }
        if let Some(ref ip) = req.last_entered_ip {
            if !ip.trim().is_empty() {
                cfg.client.last_entered_ip = ip.trim().to_string();
            }
        }
    });
    if need_reload {
        if let Some(ref notify) = state.reload_notify {
            let n = Arc::clone(notify);
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                n.notify_one();
            });
        }
    }
    Json(serde_json::json!({
        "role": format!("{:?}", updated.role),
        "reloadTriggered": need_reload
    }))
}

async fn post_wifi_pin(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let net = get_host_network_snapshot();
    state.config_store.update(|cfg| {
        if cfg.role != BridgeRole::WifiServer {
            cfg.role = BridgeRole::WifiServer;
        }
        if !net.primary_mac.trim().is_empty() {
            cfg.server.primary_mac = net.primary_mac;
            cfg.server.all_macs = net.all_macs;
        }
    });
    let pin = state.pairing.generate_pin();
    Json(serde_json::json!({
        "pin": pin.pin,
        "expiresAtUtc": pin.expires_at_utc,
        "ttlSeconds": pin.ttl_seconds,
        "role": "WifiServer"
    }))
}

#[derive(Debug, Clone, Deserialize, Default)]
struct QrQueryParams {
    #[serde(default)]
    fresh: Option<u8>,
    #[serde(default)]
    mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QrConnectionInfo {
    url: String,
    svg: String,
    pin: String,
    ttl_seconds: i64,
    server_host: String,
    server_ip: String,
    server_port: u16,
    remote_url: String,
    tailscale_ip: String,
    mode: String,
    from_remote: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemotePinResponseDto {
    pin: String,
    ttl_seconds: i64,
    server_ip: String,
    server_port: u16,
    host_name: String,
    #[serde(default)]
    remote_url: String,
    #[serde(default)]
    tailscale_ip: String,
}

fn encode_query_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        let ch = *b as char;
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '~') {
            out.push(ch);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

pub fn build_smart_connect_url_with_remote(
    base_url_or_ip: &str,
    lan_host: &str,
    port: u16,
    pin: &str,
    host_name: &str,
    remote_url: &str,
) -> String {
    let base = build_server_base_url(base_url_or_ip, port);
    let mut url = format!(
        "{base}/connect?host={}&port={}",
        encode_query_component(lan_host.trim()),
        port
    );
    if !pin.trim().is_empty() {
        url.push_str("&pin=");
        url.push_str(&encode_query_component(pin.trim()));
    }
    if !host_name.trim().is_empty() {
        url.push_str("&name=");
        url.push_str(&encode_query_component(host_name.trim()));
    }
    if !remote_url.trim().is_empty() {
        url.push_str("&remote=");
        url.push_str(&encode_query_component(remote_url.trim().trim_end_matches('/')));
    }
    url
}

pub fn build_smart_connect_url_with_ts(
    ip: &str,
    port: u16,
    pin: &str,
    host_name: &str,
    tailscale_host: &str,
) -> String {
    let mut url = format!(
        "http://{}:{}/connect?host={}&port={}",
        ip.trim(),
        port,
        encode_query_component(ip.trim()),
        port
    );
    if !pin.trim().is_empty() {
        url.push_str("&pin=");
        url.push_str(&encode_query_component(pin.trim()));
    }
    if !host_name.trim().is_empty() {
        url.push_str("&name=");
        url.push_str(&encode_query_component(host_name.trim()));
    }
    if !tailscale_host.trim().is_empty() {
        url.push_str("&ts=");
        url.push_str(&encode_query_component(tailscale_host.trim()));
    }
    url
}

pub fn build_smart_connect_url(ip: &str, port: u16, pin: &str, host_name: &str) -> String {
    build_smart_connect_url_with_ts(ip, port, pin, host_name, "")
}

async fn post_wifi_remote_pin(
    State(state): State<Arc<AppState>>,
    Query(q): Query<QrQueryParams>,
) -> impl IntoResponse {
    let net = get_host_network_snapshot();
    let cfg = state.config_store.load();
    let force_fresh = q.fresh.unwrap_or(0) != 0;
    let pin_info = if force_fresh {
        state.pairing.generate_pin()
    } else {
        match state.pairing.get_active_pin() {
            Some(p) if p.ttl_seconds >= 25 => p,
            _ => state.pairing.generate_pin(),
        }
    };
    let server_ip = net
        .primary_ip
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let tailscale_ip = net.tailscale_ip.map(|ip| ip.to_string()).unwrap_or_default();
    let host_name = if cfg.server.display_name.trim().is_empty() {
        machine_name()
    } else {
        cfg.server.display_name
    };
    Json(serde_json::json!({
        "pin": pin_info.pin,
        "ttlSeconds": pin_info.ttl_seconds,
        "serverIp": server_ip,
        "remoteUrl": cfg.server.public_url,
        "tailscaleIp": tailscale_ip,
        "serverPort": cfg.listen_port,
        "hostName": host_name,
    }))
}

async fn resolve_qr_connection_info(
    state: &AppState,
    force_fresh: bool,
    mode: Option<&str>,
) -> QrConnectionInfo {
    let want_remote = mode
        .map(|m| !m.eq_ignore_ascii_case("lan"))
        .unwrap_or(true);
    let cfg = state.config_store.load();
    if cfg.role == BridgeRole::WifiClient {
        if let Some(ref ps) = cfg.client.paired_server {
            let suffix = if force_fresh { "?fresh=1" } else { "" };
            let base = build_server_base_url(&ps.last_known_ip, ps.port);
            let remote_pin_url = format!("{base}/api/wifi/remote-pin{suffix}");
            if let Ok(resp) = state
                .http_client
                .post(&remote_pin_url)
                .bearer_auth(&ps.auth_token)
                .timeout(std::time::Duration::from_secs(2))
                .send()
                .await
            {
                if resp.status().is_success() {
                    if let Ok(dto) = resp.json::<RemotePinResponseDto>().await {
                        let lan_ip = if dto.server_ip.trim().is_empty() {
                            ps.last_known_ip.clone()
                        } else {
                            dto.server_ip
                        };
                        let rem_url = if !dto.remote_url.trim().is_empty() {
                            dto.remote_url
                        } else if !ps.remote_url.trim().is_empty() {
                            ps.remote_url.clone()
                        } else {
                            ps.tailscale_address.clone()
                        };
                        let port = if dto.server_port == 0 {
                            ps.port
                        } else {
                            dto.server_port
                        };
                        let host = if dto.host_name.trim().is_empty() {
                            ps.host_name.clone()
                        } else {
                            dto.host_name
                        };
                        let use_remote = want_remote && !rem_url.trim().is_empty();
                        let entry_target = if use_remote {
                            rem_url.clone()
                        } else {
                            lan_ip.clone()
                        };
                        let url = build_smart_connect_url_with_remote(
                            &entry_target,
                            &lan_ip,
                            port,
                            &dto.pin,
                            &host,
                            &rem_url,
                        );
                        let svg = render_qr_svg(&url).unwrap_or_default();
                        return QrConnectionInfo {
                            url,
                            svg,
                            pin: dto.pin,
                            ttl_seconds: dto.ttl_seconds,
                            server_host: host,
                            server_ip: if use_remote { rem_url.clone() } else { lan_ip },
                            server_port: port,
                            remote_url: rem_url,
                            tailscale_ip: dto.tailscale_ip,
                            mode: if use_remote { "remote" } else { "lan" }.to_string(),
                            from_remote: true,
                        };
                    }
                }
            }
            let rem_url = if !ps.remote_url.trim().is_empty() {
                ps.remote_url.clone()
            } else {
                ps.tailscale_address.clone()
            };
            let use_remote = want_remote && !rem_url.trim().is_empty();
            let entry_target = if use_remote {
                rem_url.clone()
            } else {
                ps.last_known_ip.clone()
            };
            let url = build_smart_connect_url_with_remote(
                &entry_target,
                &ps.last_known_ip,
                ps.port,
                "",
                &ps.host_name,
                &rem_url,
            );
            let svg = render_qr_svg(&url).unwrap_or_default();
            return QrConnectionInfo {
                url,
                svg,
                pin: String::new(),
                ttl_seconds: 0,
                server_host: ps.host_name.clone(),
                server_ip: entry_target,
                server_port: ps.port,
                remote_url: rem_url,
                tailscale_ip: String::new(),
                mode: if use_remote { "remote" } else { "lan" }.to_string(),
                from_remote: false,
            };
        }
    }

    let net = get_host_network_snapshot();
    let pin_info = if force_fresh {
        state.pairing.generate_pin()
    } else {
        match state.pairing.get_active_pin() {
            Some(p) if p.ttl_seconds >= 25 => p,
            _ => state.pairing.generate_pin(),
        }
    };
    let lan_ip = net
        .primary_ip
        .map(|x| x.to_string())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let rem_url = cfg.server.public_url.trim().to_string();
    let use_remote = want_remote && !rem_url.is_empty();
    let entry_target = if use_remote {
        rem_url.clone()
    } else {
        lan_ip.clone()
    };
    let host_name = if cfg.server.display_name.trim().is_empty() {
        machine_name()
    } else {
        cfg.server.display_name
    };
    let url = build_smart_connect_url_with_remote(
        &entry_target,
        &lan_ip,
        cfg.listen_port,
        &pin_info.pin,
        &host_name,
        &rem_url,
    );
    let svg = render_qr_svg(&url).unwrap_or_default();
    QrConnectionInfo {
        url,
        svg,
        pin: pin_info.pin,
        ttl_seconds: pin_info.ttl_seconds,
        server_host: host_name,
        server_ip: entry_target,
        server_port: cfg.listen_port,
        remote_url: rem_url,
        tailscale_ip: net.tailscale_ip.map(|x| x.to_string()).unwrap_or_default(),
        mode: if use_remote { "remote" } else { "lan" }.to_string(),
        from_remote: false,
    }
}

async fn get_wifi_qr(
    State(state): State<Arc<AppState>>,
    Query(q): Query<QrQueryParams>,
) -> impl IntoResponse {
    let info =
        resolve_qr_connection_info(&state, q.fresh.unwrap_or(0) != 0, q.mode.as_deref()).await;
    (
        [
            (header::CONTENT_TYPE, "image/svg+xml; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        info.svg,
    )
}

async fn get_wifi_qr_info(
    State(state): State<Arc<AppState>>,
    Query(q): Query<QrQueryParams>,
) -> impl IntoResponse {
    let info =
        resolve_qr_connection_info(&state, q.fresh.unwrap_or(0) != 0, q.mode.as_deref()).await;
    Json(info)
}

#[derive(Debug, Deserialize, Default)]
struct ConnectQuery {
    host: Option<String>,
    port: Option<u16>,
    pin: Option<String>,
    name: Option<String>,
    ts: Option<String>,
    remote: Option<String>,
    install: Option<String>,
}

pub fn render_connect_landing_html(
    host: &str,
    port: u16,
    pin: &str,
    name: &str,
    install_mode: bool,
) -> String {
    render_connect_landing_html_with_ts(host, port, pin, name, "", install_mode)
}

pub fn render_connect_landing_html_with_ts(
    host: &str,
    port: u16,
    pin: &str,
    name: &str,
    remote_or_ts: &str,
    install_mode: bool,
) -> String {
    let display_name = if name.trim().is_empty() {
        host.to_string()
    } else {
        name.trim().to_string()
    };
    let extra_trimmed = remote_or_ts.trim();
    let remote_suffix = if extra_trimmed.is_empty() {
        String::new()
    } else if extra_trimmed.starts_with("http://") || extra_trimmed.starts_with("https://") {
        format!("&remote={}", encode_query_component(extra_trimmed))
    } else {
        format!("&ts={}", encode_query_component(extra_trimmed))
    };
    let scheme_url = format!(
        "canonlbp2900://pair?host={}&port={}&pin={}{}",
        encode_query_component(host),
        port,
        encode_query_component(pin),
        remote_suffix
    );
    let fallback_base = if extra_trimmed.starts_with("https://") || extra_trimmed.starts_with("http://") {
        extra_trimmed.trim_end_matches('/').to_string()
    } else {
        format!("http://{}:{}", host, port)
    };
    let fallback_url = format!(
        "{}/connect?host={}&port={}&pin={}&name={}{}&install=1",
        fallback_base,
        encode_query_component(host),
        port,
        encode_query_component(pin),
        encode_query_component(&display_name),
        remote_suffix
    );
    let intent_url = format!(
        "intent://pair?host={}&port={}&pin={}{}#Intent;scheme=canonlbp2900;package=com.canonlbp2900.mobile;S.browser_fallback_url={};end",
        encode_query_component(host),
        port,
        encode_query_component(pin),
        remote_suffix,
        encode_query_component(&fallback_url)
    );

    let scheme_js = serde_json::to_string(&scheme_url).unwrap_or_else(|_| "\"\"".to_string());
    let intent_js = serde_json::to_string(&intent_url).unwrap_or_else(|_| "\"\"".to_string());
    let install_js = if install_mode { "true" } else { "false" };
    let pin_html = if pin.trim().is_empty() {
        "не указан".to_string()
    } else {
        escape_html(pin.trim())
    };

    format!(
        r#"<!doctype html>
<html lang="ru">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover" />
  <title>Canon LBP2900 — Подключение телефона</title>
  <style>
    :root {{ color-scheme: dark; }}
    * {{ box-sizing: border-box; margin: 0; padding: 0; }}
    body {{
      min-height: 100vh;
      font-family: "Segoe UI Variable", -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif;
      background: radial-gradient(760px 420px at 50% 0%, rgba(59,130,246,0.16), transparent 60%), #111216;
      color: #f3f3f5;
      display: flex;
      align-items: center;
      justify-content: center;
      padding: 20px;
    }}
    .card {{
      width: 100%;
      max-width: 420px;
      background: #1b1d23;
      border: 1px solid rgba(255,255,255,0.10);
      border-radius: 20px;
      padding: 24px 20px;
      box-shadow: 0 24px 60px rgba(0,0,0,0.55);
    }}
    .pill {{
      display: inline-flex;
      align-items: center;
      gap: 6px;
      padding: 4px 11px;
      border-radius: 999px;
      background: rgba(59,130,246,0.16);
      color: #60a5fa;
      font-size: 11.5px;
      font-weight: 600;
      margin-bottom: 12px;
    }}
    h1 {{ margin: 0 0 6px; font-size: 21px; line-height: 1.25; }}
    .sub {{ margin: 0 0 16px; color: #a2a7b2; font-size: 13.5px; line-height: 1.45; }}
    .meta {{
      background: #14161b;
      border: 1px solid rgba(255,255,255,0.08);
      border-radius: 14px;
      padding: 12px 14px;
      font-size: 13px;
      margin-bottom: 16px;
    }}
    .meta-row {{ display: flex; justify-content: space-between; padding: 4px 0; gap: 12px; }}
    .meta-k {{ color: #707684; }}
    .meta-v {{ font-weight: 600; font-variant-numeric: tabular-nums; color: #f3f3f5; }}
    .btn {{
      display: block;
      width: 100%;
      text-align: center;
      text-decoration: none;
      border-radius: 12px;
      padding: 13px 16px;
      font-size: 14.5px;
      font-weight: 600;
      margin-bottom: 10px;
      cursor: pointer;
    }}
    .btn-primary {{ background: #3b82f6; color: #ffffff; }}
    .btn-secondary {{ background: #252830; color: #f3f3f5; border: 1px solid rgba(255,255,255,0.14); }}
    .note {{ font-size: 12px; color: #707684; line-height: 1.45; margin-top: 8px; }}
  </style>
</head>
<body>
  <div class="card">
    <div class="pill">Canon LBP2900 · Умное подключение</div>
    <h1>Сервер {name_html}</h1>
    <p class="sub" id="statusText">Пытаемся открыть приложение Canon LBP2900...</p>
    <div class="meta">
      <div class="meta-row"><span class="meta-k">Адрес сервера</span><span class="meta-v">{host_html}:{port}</span></div>
      <div class="meta-row"><span class="meta-k">PIN привязки</span><span class="meta-v">{pin_html}</span></div>
    </div>
    <a class="btn btn-primary" id="openBtn" href="{scheme_attr}">Открыть в приложении Canon LBP2900</a>
    <a class="btn btn-secondary" id="downloadBtn" href="/download/android.apk" download="CanonLbp2900-Mobile.apk">Скачать и установить APK (Android)</a>
    <div class="note">Если приложение не установлено, скачайте APK, разрешите установку из браузера, затем вернитесь и нажмите «Открыть в приложении Canon LBP2900» — сервер подключится автоматически.</div>
  </div>
  <script>
    (function() {{
      var schemeUrl = {scheme_js};
      var intentUrl = {intent_js};
      var installMode = {install_js};
      var statusEl = document.getElementById('statusText');

      function startApkDownload() {{
        statusEl.textContent = 'Приложение не найдено — запускаем скачивание CanonLbp2900-Mobile.apk...';
        var a = document.createElement('a');
        a.href = '/download/android.apk';
        a.download = 'CanonLbp2900-Mobile.apk';
        document.body.appendChild(a);
        a.click();
        a.remove();
      }}

      if (installMode) {{
        setTimeout(startApkDownload, 250);
        return;
      }}

      var ua = navigator.userAgent || '';
      var isAndroidChrome = /Android/i.test(ua) && /Chrome/i.test(ua) && !/EdgA|OPR|YaBrowser|SamsungBrowser|MiuiBrowser|Firefox/i.test(ua);
      if (isAndroidChrome) {{
        window.location.href = intentUrl;
      }} else {{
        var hidden = false;
        document.addEventListener('visibilitychange', function() {{
          if (document.hidden) hidden = true;
        }});
        window.location.href = schemeUrl;
        setTimeout(function() {{
          if (!hidden && !document.hidden) {{
            startApkDownload();
          }}
        }}, 1400);
      }}
    }})();
  </script>
</body>
</html>"#,
        name_html = escape_html(&display_name),
        host_html = escape_html(host),
        port = port,
        pin_html = pin_html,
        scheme_attr = escape_html(&scheme_url),
        scheme_js = scheme_js,
        intent_js = intent_js,
        install_js = install_js,
    )
}

async fn get_connect_page(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ConnectQuery>,
) -> impl IntoResponse {
    let cfg = state.config_store.load();
    let net = get_host_network_snapshot();
    let host = q
        .host
        .filter(|h| !h.trim().is_empty())
        .or_else(|| net.primary_ip.map(|ip| ip.to_string()))
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let port = q.port.unwrap_or(cfg.listen_port);
    let pin = q.pin.unwrap_or_default();
    let name = q.name.filter(|n| !n.trim().is_empty()).unwrap_or_else(|| {
        if cfg.server.display_name.trim().is_empty() {
            machine_name()
        } else {
            cfg.server.display_name.clone()
        }
    });
    let install_mode = q.install.as_deref() == Some("1");
    let extra_remote = q
        .remote
        .filter(|r| !r.trim().is_empty())
        .or_else(|| q.ts.filter(|t| !t.trim().is_empty()))
        .or_else(|| {
            if !cfg.server.public_url.trim().is_empty() {
                Some(cfg.server.public_url.clone())
            } else {
                net.tailscale_ip.map(|ip| ip.to_string())
            }
        })
        .unwrap_or_default();
    Html(render_connect_landing_html_with_ts(
        &host,
        port,
        &pin,
        &name,
        &extra_remote,
        install_mode,
    ))
}

fn find_android_apk_path() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("CanonLbp2900-Mobile.apk"));
        }
    }
    candidates.push(default_data_dir().join("app").join("CanonLbp2900-Mobile.apk"));
    candidates.push(PathBuf::from("android/dist/CanonLbp2900-Mobile.apk"));
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("android")
            .join("dist")
            .join("CanonLbp2900-Mobile.apk"),
    );
    candidates.into_iter().find(|p| p.is_file())
}

async fn get_download_android_apk() -> impl IntoResponse {
    let Some(path) = find_android_apk_path() else {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            Bytes::from_static(b"CanonLbp2900-Mobile.apk not found on print server."),
        )
            .into_response();
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/vnd.android.package-archive"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"CanonLbp2900-Mobile.apk\"",
                ),
                (header::CACHE_CONTROL, "no-store"),
            ],
            Bytes::from(bytes),
        )
            .into_response(),
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            Bytes::from_static(b"Failed to read CanonLbp2900-Mobile.apk."),
        )
            .into_response(),
    }
}

async fn get_wifi_clients(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.config_store.load();
    let list: Vec<_> = cfg
        .server
        .paired_clients
        .iter()
        .map(|c| {
            serde_json::json!({
                "clientId": c.client_id,
                "clientName": c.client_name,
                "pairedAtUtc": c.paired_at_utc
            })
        })
        .collect();
    Json(list)
}

async fn post_revoke_client(
    State(state): State<Arc<AppState>>,
    Path(client_id): Path<String>,
) -> impl IntoResponse {
    if state.pairing.revoke_client(&client_id) {
        StatusCode::OK
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn post_wifi_discover(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.config_store.load();
    let list = discover_servers_udp(cfg.discovery_port, 1500).await;
    Json(list)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WifiConnectRequest {
    ip_address: String,
    #[serde(default = "default_http_port")]
    port: u16,
    pin: String,
    instance_id: Option<String>,
    host_name: Option<String>,
    mac_address: Option<String>,
    alternate_macs: Option<Vec<String>>,
    broadcast_address: Option<String>,
}

fn default_http_port() -> u16 {
    16310
}

async fn post_wifi_connect(
    State(state): State<Arc<AppState>>,
    Json(req): Json<WifiConnectRequest>,
) -> impl IntoResponse {
    if !req.ip_address.trim().is_empty() {
        let ip_trim = req.ip_address.trim().to_string();
        state.config_store.update(|c| c.client.last_entered_ip = ip_trim);
    }
    let port = if req.port == 0 { 16310 } else { req.port };
    let uname = std::env::var("USERNAME").unwrap_or_else(|_| "user".to_string());
    let cid = format!("{}-{}", machine_name(), uname);
    let body = serde_json::json!({
        "pin": req.pin,
        "clientId": cid,
        "clientName": machine_name()
    });
    let url = format!("http://{}:{port}/api/wifi/pair", req.ip_address.trim());
    let res = match state
        .http_client
        .post(url)
        .timeout(std::time::Duration::from_secs(5))
        .json(&body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({
                    "error": format!("Не удалось подключиться к {}:{port} ({e}). Проверьте на ноутбуке: нажата ли «Новый PIN» / роль «Wi-Fi Сервер» и открыт ли Firewall.", req.ip_address)
                })),
            )
                .into_response();
        }
    };
    if !res.status().is_success() {
        let txt = res.text().await.unwrap_or_default();
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": if txt.trim().is_empty() { "Не удалось выполнить привязку по PIN.".to_string() } else { txt }
            })),
        )
            .into_response();
    }
    let Ok(val) = res.json::<serde_json::Value>().await else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Некорректный ответ от сервера при привязке." })),
        )
            .into_response();
    };
    let token = val.get("token").and_then(|v| v.as_str()).unwrap_or("").to_string();
    let instance_id = val
        .get("instanceId")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or(req.instance_id)
        .unwrap_or_default();
    let host_name = val
        .get("hostName")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or(req.host_name)
        .unwrap_or_else(|| req.ip_address.clone());
    let mac = val
        .get("macAddress")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or(req.mac_address)
        .unwrap_or_default();
    let mut alt_macs = req.alternate_macs.unwrap_or_default();
    if let Some(arr) = val.get("allMacs").and_then(|v| v.as_array()) {
        alt_macs = arr
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .filter(|s| !s.trim().is_empty())
            .collect();
    }

    let paired_ts = val
        .get("tailscaleIp")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let trimmed = req.ip_address.trim();
            if trimmed.ends_with(".ts.net")
                || trimmed
                    .parse::<std::net::Ipv4Addr>()
                    .map(crate::network::is_tailscale_ipv4)
                    .unwrap_or(false)
            {
                trimmed.to_string()
            } else {
                String::new()
            }
        });

    let paired_remote = val
        .get("remoteUrl")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();

    state.config_store.update(|c| {
        c.role = BridgeRole::WifiClient;
        c.client.paired_server = Some(PairedServerConfig {
            instance_id,
            host_name: host_name.clone(),
            last_known_ip: req.ip_address.trim().to_string(),
            remote_url: paired_remote.clone(),
            tailscale_address: paired_ts.clone(),
            port,
            mac_address: mac,
            alternate_macs: alt_macs,
            broadcast_address: req.broadcast_address.unwrap_or_default(),
            auth_token: token,
            paired_at_utc: Utc::now(),
        });
    });

    Json(serde_json::json!({
        "connected": true,
        "hostName": host_name,
        "ipAddress": req.ip_address,
        "remoteUrl": paired_remote,
        "tailscaleAddress": paired_ts,
        "port": port
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteUrlRequest {
    remote_url: String,
}

fn normalize_remote_tunnel_url(raw: &str) -> Result<String, String> {
    let mut s = raw.trim().trim_end_matches('/').to_string();
    if s.is_empty() {
        return Ok(String::new());
    }
    if !s.starts_with("http://") && !s.starts_with("https://") {
        s = format!("https://{s}");
    }
    if reqwest::Url::parse(&s).is_err() {
        return Err("Некорректный URL туннеля (укажите например https://xxxx.tuna.am).".to_string());
    }
    Ok(s)
}

async fn post_wifi_remote_url(
    State(state): State<Arc<AppState>>,
    Json(req): Json<RemoteUrlRequest>,
) -> impl IntoResponse {
    let normalized = match normalize_remote_tunnel_url(&req.remote_url) {
        Ok(u) => u,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    };

    let cfg_now = state.config_store.load();
    if cfg_now.role == BridgeRole::WifiClient {
        let mut has_paired = false;
        state.config_store.update(|c| {
            if let Some(ref mut ps) = c.client.paired_server {
                has_paired = true;
                ps.remote_url = normalized.clone();
                ps.tailscale_address.clear();
            }
        });
        if !has_paired {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": "Сначала привяжите сервер печати, затем укажите URL HTTPS-туннеля." })),
            )
                .into_response();
        }
    } else {
        state.config_store.update(|c| {
            c.server.public_url = normalized.clone();
        });
    }

    let mut ping_ok = false;
    if !normalized.is_empty() {
        let url = format!("{normalized}/api/wifi/ping");
        if let Ok(resp) = state
            .http_client
            .get(url)
            .timeout(std::time::Duration::from_secs(4))
            .send()
            .await
        {
            ping_ok = resp.status().is_success();
        }
    }

    Json(serde_json::json!({
        "saved": true,
        "remoteUrl": normalized,
        "reachable": ping_ok
    }))
    .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TailscaleAddressRequest {
    tailscale_address: String,
}

fn normalize_tailscale_host(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    for prefix in ["http://", "https://"] {
        if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
            s = s[prefix.len()..].to_string();
        }
    }
    if let Some((before_slash, _)) = s.split_once('/') {
        s = before_slash.to_string();
    }
    if let Some((host_only, _)) = s.split_once(':') {
        s = host_only.to_string();
    }
    s.trim().to_string()
}

async fn post_wifi_tailscale(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TailscaleAddressRequest>,
) -> impl IntoResponse {
    let normalized = normalize_tailscale_host(&req.tailscale_address);
    let mut has_paired = false;
    state.config_store.update(|c| {
        if let Some(ref mut ps) = c.client.paired_server {
            has_paired = true;
            ps.tailscale_address = normalized.clone();
        }
    });
    if !has_paired {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Сначала привяжите сервер печати, затем сохраните адрес Tailscale." })),
        )
            .into_response();
    }

    let mut ping_ok = false;
    if !normalized.is_empty() {
        let port = state
            .config_store
            .load()
            .client
            .paired_server
            .map(|ps| ps.port)
            .unwrap_or(16310);
        let url = format!("http://{}:{}/api/wifi/ping", normalized, port);
        if let Ok(resp) = state
            .http_client
            .get(url)
            .timeout(std::time::Duration::from_secs(2))
            .send()
            .await
        {
            ping_ok = resp.status().is_success();
        }
    }

    Json(serde_json::json!({
        "saved": true,
        "tailscaleAddress": normalized,
        "reachable": ping_ok
    }))
    .into_response()
}

async fn post_wifi_disconnect(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    state.config_store.update(|c| c.client.paired_server = None);
    StatusCode::OK
}

async fn post_wifi_wol_test(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let (woke_up, elapsed_ms, message) = state.relay.test_wake_on_lan().await;
    Json(serde_json::json!({
        "wokeUp": woke_up,
        "elapsedMs": elapsed_ms,
        "message": message
    }))
}

async fn post_wifi_spool_flush(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let delivered = state.relay.flush_now().await;
    Json(serde_json::json!({ "delivered": delivered }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoteJobMetadataDto {
    job_name: Option<String>,
    file_name: Option<String>,
    content_type: Option<String>,
    media: Option<String>,
    copies: Option<i32>,
    page_ranges: Option<String>,
    source_host: Option<String>,
    profile: Option<PrintProfile>,
}

async fn post_remote_jobs(
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> impl IntoResponse {
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut file_name: Option<String> = None;
    let mut meta: Option<RemoteJobMetadataDto> = None;

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        if name == "file" {
            file_name = field.file_name().map(str::to_string);
            if let Ok(b) = field.bytes().await {
                file_bytes = Some(b.to_vec());
            }
        } else if name == "metadata" {
            if let Ok(txt) = field.text().await {
                meta = serde_json::from_str(&txt).ok();
            }
        }
    }

    let Some(data) = file_bytes.filter(|b| !b.is_empty()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Отсутствует файл задания." })),
        )
            .into_response();
    };

    let mut profile = meta
        .as_ref()
        .and_then(|m| m.profile.clone())
        .unwrap_or_else(|| state.queue.current_profile());
    if let Some(m) = meta.as_ref().and_then(|m| m.media.as_deref()) {
        if !m.trim().is_empty() {
            profile.paper = PaperFormat::from_ipp_media(Some(m));
        }
    }
    let copies = meta.as_ref().and_then(|m| m.copies).unwrap_or(1).clamp(1, 99);
    let page_ranges_str = meta.as_ref().and_then(|m| m.page_ranges.clone());
    let ranges = match PageRangeHelper::try_parse(page_ranges_str.as_deref()) {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    };
    let effective_file_name = meta
        .as_ref()
        .and_then(|m| m.file_name.clone())
        .or_else(|| file_name.clone());
    let content_type = meta.as_ref().and_then(|m| m.content_type.clone());

    let pages = match UniversalDocumentRenderer::render_async(
        &data,
        &profile,
        content_type.as_deref(),
        effective_file_name.as_deref(),
        &ranges,
        copies,
    )
    .await
    {
        Ok(p) => p,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    };

    let job_name = meta
        .as_ref()
        .and_then(|m| m.job_name.clone())
        .or(file_name)
        .unwrap_or_else(|| "Wi-Fi документ".to_string());
    let source_host = meta.and_then(|m| m.source_host);
    let j = state.queue.enqueue_pages(
        job_name,
        pages,
        Some(profile.manual_duplex),
        None,
        copies,
        page_ranges_str,
        source_host,
    );

    Json(serde_json::json!({
        "jobId": j.id,
        "status": j.status
    }))
    .into_response()
}

async fn post_remote_batch(
    State(state): State<Arc<AppState>>,
    mut multipart: Multipart,
) -> impl IntoResponse {
    let mut files: Vec<(Option<String>, Option<String>, Vec<u8>)> = Vec::new();
    let mut meta: Option<RemoteJobMetadataDto> = None;

    while let Ok(Some(field)) = multipart.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        if name == "metadata" {
            if let Ok(txt) = field.text().await {
                meta = serde_json::from_str(&txt).ok();
            }
        } else {
            let fname = field.file_name().map(str::to_string);
            let ct = field.content_type().map(str::to_string);
            if let Ok(b) = field.bytes().await {
                if !b.is_empty() {
                    files.push((fname, ct, b.to_vec()));
                }
            }
        }
    }

    if files.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Отсутствуют файлы пакета." })),
        )
            .into_response();
    }

    let mut profile = meta
        .as_ref()
        .and_then(|m| m.profile.clone())
        .unwrap_or_else(|| state.queue.current_profile());
    if let Some(m) = meta.as_ref().and_then(|m| m.media.as_deref()) {
        if !m.trim().is_empty() {
            profile.paper = PaperFormat::from_ipp_media(Some(m));
        }
    }
    let copies = meta.as_ref().and_then(|m| m.copies).unwrap_or(1).clamp(1, 99);
    let page_ranges_str = meta.as_ref().and_then(|m| m.page_ranges.clone());
    let ranges = match PageRangeHelper::try_parse(page_ranges_str.as_deref()) {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    };

    let mut per_file = profile.clone();
    per_file.n_up = 1;
    let file_count = files.len();
    let mut combined = Vec::new();
    for (fname, ct, bytes) in files {
        match UniversalDocumentRenderer::render_async(
            &bytes,
            &per_file,
            ct.as_deref(),
            fname.as_deref(),
            &[],
            1,
        )
        .await
        {
            Ok(p) => combined.extend(p),
            Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
        }
    }
    if !ranges.is_empty() {
        combined = PageRangeHelper::filter_pages(combined, &ranges);
    }
    if profile.n_up == 2 || profile.n_up == 4 {
        combined = RasterProcessor::apply_n_up_layout(combined, profile.n_up, &profile.paper);
    }
    combined = PageRangeHelper::expand_copies(combined, copies);

    let job_name = meta
        .as_ref()
        .and_then(|m| m.job_name.clone())
        .unwrap_or_else(|| format!("Пакет ({file_count} файл.)"));
    let source_host = meta.and_then(|m| m.source_host);
    let j = state.queue.enqueue_pages(
        job_name,
        combined,
        Some(profile.manual_duplex),
        None,
        copies,
        page_ranges_str,
        source_host,
    );

    Json(serde_json::json!({
        "jobId": j.id,
        "status": j.status
    }))
    .into_response()
}

fn format_page_ranges(ranges: &[(i32, i32)]) -> String {
    ranges
        .iter()
        .map(|&(a, b)| if a == b { format!("{a}") } else { format!("{a}-{b}") })
        .collect::<Vec<_>>()
        .join(", ")
}

pub const CURRENT_APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const CURRENT_ANDROID_VERSION_CODE: u32 = 4;
pub const CURRENT_ANDROID_VERSION_NAME: &str = "3.2.1";
pub const DEFAULT_GITHUB_REPO: &str = capt_core::DEFAULT_GITHUB_REPO;

pub fn effective_github_repo(cfg: &capt_core::BridgeConfig) -> String {
    let trimmed = cfg.update.github_repo.trim();
    if trimmed.is_empty() {
        DEFAULT_GITHUB_REPO.to_string()
    } else {
        trimmed.to_string()
    }
}

async fn get_app_version() -> impl IntoResponse {
    let (apk_available, apk_size, apk_sha256) = match find_android_apk_path() {
        Some(path) => match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let mut h = Sha256::new();
                h.update(&bytes);
                let sha = format!("{:x}", h.finalize());
                (true, bytes.len() as u64, Some(sha))
            }
            Err(_) => (false, 0, None),
        },
        None => (false, 0, None),
    };
    Json(serde_json::json!({
        "appVersion": CURRENT_APP_VERSION,
        "androidVersionCode": CURRENT_ANDROID_VERSION_CODE,
        "androidVersionName": CURRENT_ANDROID_VERSION_NAME,
        "apkAvailable": apk_available,
        "apkSize": apk_size,
        "apkSha256": apk_sha256,
        "apkDownloadPath": "/download/android.apk"
    }))
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UpdateConfigPostRequest {
    github_repo: Option<String>,
    channel: Option<String>,
    auto_check: Option<bool>,
}

fn normalize_github_repo(raw: &str) -> Result<String, String> {
    let s = raw
        .trim()
        .trim_start_matches("https://github.com/")
        .trim_start_matches("http://github.com/")
        .trim_end_matches('/')
        .trim_end_matches(".git");
    if s.is_empty() {
        return Ok(String::new());
    }
    let parts: Vec<&str> = s.split('/').filter(|p| !p.is_empty()).collect();
    if parts.len() != 2
        || parts.iter().any(|p| {
            !p.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        })
    {
        return Err("Укажите репозиторий в формате owner/repo (например user/canon-lbp2900).".to_string());
    }
    Ok(format!("{}/{}", parts[0], parts[1]))
}

pub fn parse_semver_tuple(tag: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = tag.trim().trim_start_matches(|c| c == 'v' || c == 'V');
    if trimmed.is_empty() {
        return None;
    }
    let (core, is_pre) = match trimmed.split_once('-') {
        Some((c, _)) => (c, true),
        None => (trimmed, false),
    };
    let mut nums = core.split('.').map(|p| p.parse::<u64>().ok());
    let major = nums.next()??;
    let minor = nums.next().unwrap_or(Some(0))?;
    let patch = nums.next().unwrap_or(Some(0))?;
    Some((major, minor, patch, is_pre))
}

pub fn is_newer_semver(candidate: &str, current: &str) -> bool {
    let (Some(cand), Some(curr)) = (parse_semver_tuple(candidate), parse_semver_tuple(current)) else {
        return false;
    };
    if (cand.0, cand.1, cand.2) != (curr.0, curr.1, curr.2) {
        return (cand.0, cand.1, cand.2) > (curr.0, curr.1, curr.2);
    }
    !cand.3 && curr.3
}

pub fn parse_sha256_sums(text: &str, target_file: &str) -> Option<String> {
    let target_low = target_file.trim().to_ascii_lowercase();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let mut parts = l.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(name) = parts.next() else { continue };
        let clean_name = name.trim_start_matches('*').to_ascii_lowercase();
        if clean_name == target_low && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

#[derive(Debug, Clone, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    published_at: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

async fn get_update_config(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.config_store.load();
    Json(serde_json::json!({
        "currentVersion": CURRENT_APP_VERSION,
        "androidVersionCode": CURRENT_ANDROID_VERSION_CODE,
        "androidVersionName": CURRENT_ANDROID_VERSION_NAME,
        "githubRepo": effective_github_repo(&cfg),
        "channel": cfg.update.channel,
        "autoCheck": cfg.update.auto_check,
    }))
}

async fn post_update_config(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UpdateConfigPostRequest>,
) -> impl IntoResponse {
    let repo = match req.github_repo {
        Some(ref r) => match normalize_github_repo(r) {
            Ok(norm) => Some(if norm.is_empty() {
                DEFAULT_GITHUB_REPO.to_string()
            } else {
                norm
            }),
            Err(e) => {
                return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e })))
                    .into_response()
            }
        },
        None => None,
    };
    let updated = state.config_store.update(|cfg| {
        if let Some(ref r) = repo {
            cfg.update.github_repo = r.clone();
        } else if cfg.update.github_repo.trim().is_empty() {
            cfg.update.github_repo = DEFAULT_GITHUB_REPO.to_string();
        }
        if let Some(ref ch) = req.channel {
            cfg.update.channel = if ch.eq_ignore_ascii_case("beta") {
                "beta".to_string()
            } else {
                "stable".to_string()
            };
        }
        if let Some(ac) = req.auto_check {
            cfg.update.auto_check = ac;
        }
    });
    Json(serde_json::json!({
        "saved": true,
        "githubRepo": effective_github_repo(&updated),
        "channel": updated.update.channel,
        "autoCheck": updated.update.auto_check,
    }))
    .into_response()
}

async fn fetch_target_github_release(
    client: &reqwest::Client,
    repo: &str,
    channel: &str,
) -> Result<GithubRelease, String> {
    let want_beta = channel.eq_ignore_ascii_case("beta");
    let api_url = if want_beta {
        format!("https://api.github.com/repos/{repo}/releases?per_page=10")
    } else {
        format!("https://api.github.com/repos/{repo}/releases/latest")
    };
    let resp = client
        .get(&api_url)
        .header(header::USER_AGENT, "CanonLbp2900-Updater/2.0")
        .header(header::ACCEPT, "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("Ошибка запроса к GitHub API: {e}"))?;
    if !resp.status().is_success() {
        let code = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("GitHub API вернул {code}: {body}"));
    }
    if want_beta {
        let list: Vec<GithubRelease> = resp
            .json()
            .await
            .map_err(|e| format!("Некорректный JSON релизов GitHub: {e}"))?;
        list.into_iter()
            .find(|r| !r.draft)
            .ok_or_else(|| "Подходящих релизов на GitHub не найдено.".to_string())
    } else {
        resp.json::<GithubRelease>()
            .await
            .map_err(|e| format!("Некорректный JSON релиза GitHub: {e}"))
    }
}

async fn get_update_check(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.config_store.load();
    let repo = effective_github_repo(&cfg);
    let rel = match fetch_target_github_release(&state.http_client, &repo, &cfg.update.channel).await {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e }))).into_response(),
    };
    let latest_version = rel.tag_name.trim().trim_start_matches(|c| c == 'v' || c == 'V').to_string();
    let update_available = is_newer_semver(&rel.tag_name, CURRENT_APP_VERSION);
    let exe_asset = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("canon-lbp2900.exe"));
    let apk_asset = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("CanonLbp2900-Mobile.apk"));
    let sha_asset = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"));

    Json(serde_json::json!({
        "currentVersion": CURRENT_APP_VERSION,
        "latestVersion": latest_version,
        "tagName": rel.tag_name,
        "releaseName": rel.name,
        "changelog": rel.body,
        "htmlUrl": rel.html_url,
        "publishedAt": rel.published_at,
        "prerelease": rel.prerelease,
        "updateAvailable": update_available,
        "hasExeAsset": exe_asset.is_some(),
        "exeSize": exe_asset.map(|a| a.size).unwrap_or(0),
        "hasApkAsset": apk_asset.is_some(),
        "hasSha256Sums": sha_asset.is_some(),
    }))
    .into_response()
}

async fn post_update_apply(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let active_jobs = state
        .queue
        .get_all_jobs()
        .into_iter()
        .filter(|j| {
            !matches!(
                j.status.as_str(),
                "Completed" | "Cancelled" | "Error"
            )
        })
        .count();
    if active_jobs > 0 {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": format!("В очереди есть активные задания ({active_jobs}). Дождитесь завершения печати перед обновлением.")
            })),
        )
            .into_response();
    }

    let cfg = state.config_store.load();
    let repo = effective_github_repo(&cfg);

    let rel = match fetch_target_github_release(&state.http_client, &repo, &cfg.update.channel).await {
        Ok(r) => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "error": e }))).into_response(),
    };
    let Some(exe_asset) = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("canon-lbp2900.exe"))
    else {
        return (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": "В релизе GitHub не найден файл canon-lbp2900.exe."
            })),
        )
            .into_response();
    };

    let sha_text = if let Some(sha_asset) = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
    {
        state
            .http_client
            .get(&sha_asset.browser_download_url)
            .header(header::USER_AGENT, "CanonLbp2900-Updater/2.0")
            .timeout(std::time::Duration::from_secs(15))
            .send()
            .await
            .ok()
            .and_then(|r| if r.status().is_success() { Some(r) } else { None })
            .map(|r| r.text())
    } else {
        None
    };
    let sha_body = match sha_text {
        Some(fut) => fut.await.unwrap_or_default(),
        None => String::new(),
    };

    let exe_resp = match state
        .http_client
        .get(&exe_asset.browser_download_url)
        .header(header::USER_AGENT, "CanonLbp2900-Updater/2.0")
        .timeout(std::time::Duration::from_secs(60))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "error": format!("Не удалось скачать exe: HTTP {}", r.status()) })),
            )
                .into_response()
        }
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "error": format!("Ошибка скачивания exe: {e}") })),
            )
                .into_response()
        }
    };
    let exe_bytes = match exe_resp.bytes().await {
        Ok(b) if b.len() > 512 * 1024 => b,
        _ => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({ "error": "Скачанный файл canon-lbp2900.exe повреждён или слишком мал." })),
            )
                .into_response()
        }
    };

    let mut hasher = Sha256::new();
    hasher.update(&exe_bytes);
    let actual_sha = format!("{:x}", hasher.finalize());
    if let Some(expected) = parse_sha256_sums(&sha_body, &exe_asset.name) {
        if actual_sha != expected {
            return (
                StatusCode::BAD_GATEWAY,
                Json(serde_json::json!({
                    "error": format!("Ошибка SHA-256: ожидалось {expected}, получено {actual_sha}.")
                })),
            )
                .into_response();
        }
    }

    let Ok(cur_exe) = std::env::current_exe() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "Не удалось определить путь к текущему exe." })),
        )
            .into_response();
    };
    let Some(app_dir) = cur_exe.parent() else {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": "Некорректная директория приложения." })),
        )
            .into_response();
    };

    if let Some(apk_asset) = rel
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("CanonLbp2900-Mobile.apk"))
    {
        if let Ok(r) = state
            .http_client
            .get(&apk_asset.browser_download_url)
            .header(header::USER_AGENT, "CanonLbp2900-Updater/2.0")
            .timeout(std::time::Duration::from_secs(30))
            .send()
            .await
        {
            if r.status().is_success() {
                if let Ok(apk_bytes) = r.bytes().await {
                    let sha_ok = parse_sha256_sums(&sha_body, &apk_asset.name)
                        .map(|exp| {
                            let mut h = Sha256::new();
                            h.update(&apk_bytes);
                            format!("{:x}", h.finalize()) == exp
                        })
                        .unwrap_or(true);
                    if sha_ok && apk_bytes.len() > 4096 {
                        let _ = tokio::fs::write(app_dir.join("CanonLbp2900-Mobile.apk"), &apk_bytes).await;
                    }
                }
            }
        }
    }

    let tmp_exe = app_dir.join("canon-lbp2900.new.exe");
    let bak_exe = app_dir.join("canon-lbp2900.bak.exe");
    if let Err(e) = tokio::fs::write(&tmp_exe, &exe_bytes).await {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Не удалось записать обновление: {e}") })),
        )
            .into_response();
    }
    let _ = tokio::fs::remove_file(&bak_exe).await;
    if let Err(e) = tokio::fs::rename(&cur_exe, &bak_exe).await {
        let _ = tokio::fs::remove_file(&tmp_exe).await;
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Не удалось создать бэкап .bak: {e}") })),
        )
            .into_response();
    }
    if let Err(e) = tokio::fs::rename(&tmp_exe, &cur_exe).await {
        let _ = tokio::fs::rename(&bak_exe, &cur_exe).await;
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Сбой подмены exe (выполнен откат): {e}") })),
        )
            .into_response();
    }

    let launch_exe = cur_exe.to_string_lossy().to_string();
    let launch_args: Vec<String> = std::env::args().skip(1).collect();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        let args_joined = launch_args.join(" ");
        let cmd_line = format!("timeout /t 2 /nobreak >nul & start \"\" \"{launch_exe}\" {args_joined}");
        let _ = std::process::Command::new("cmd.exe")
            .args(["/C", &cmd_line])
            .spawn();
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        std::process::exit(0);
    });

    Json(serde_json::json!({
        "updated": true,
        "version": rel.tag_name,
        "sha256": actual_sha,
        "restarting": true
    }))
    .into_response()
}

async fn get_history(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let records = state.history_store.list(200);
    let daily30d: Vec<DailyCount> = state
        .history_store
        .daily_counts_30d()
        .into_iter()
        .map(|(date, pages)| DailyCount { date, pages })
        .collect();
    let remaining_pages = state.queue.remaining_toner_pages_estimate().max(0) as u32;
    let forecast = state.history_store.toner_forecast(remaining_pages);
    Json(serde_json::json!({
        "records": records,
        "daily30d": daily30d,
        "forecast": forecast,
    }))
}

async fn get_logs(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let entries = state.log_store.recent(250);
    Json(serde_json::json!({
        "entries": entries,
        "logFile": state.log_store.log_path().to_string_lossy(),
    }))
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct UiPrefsPostRequest {
    theme: Option<String>,
    toast_enabled: Option<bool>,
    taskbar_progress: Option<bool>,
    window: Option<capt_core::WindowStateConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewCaptRequest {
    file_name: Option<String>,
    #[serde(deserialize_with = "de_bytes_b64_or_vec")]
    file_bytes: Vec<u8>,
    #[serde(default = "default_one")]
    page: i32,
    #[serde(default = "default_preview_threshold")]
    threshold: i32,
    #[serde(default)]
    grid_boost: bool,
    #[serde(default)]
    preset: i32,
}

fn default_preview_threshold() -> i32 {
    135
}

pub fn render_mono_page_to_png_preview(page: &PrintPageData, dst_w: u32, dst_h: u32) -> Result<(Vec<u8>, f64), String> {
    use image::{GrayImage, ImageFormat, Luma};
    let src_w = (page.line_size_bytes.max(1) as usize) * 8;
    let src_h = page.line_count.max(1) as usize;
    let mut img = GrayImage::new(dst_w, dst_h);

    let mut total_black: u64 = 0;
    let mut total_sampled: u64 = 0;
    let stride = page.line_size_bytes.max(1) as usize;
    let buf = page.mono_1bpp.as_slice();

    for dy in 0..dst_h {
        let sy0 = (dy as usize * src_h) / dst_h as usize;
        let sy1 = (((dy + 1) as usize * src_h) / dst_h as usize).max(sy0 + 1).min(src_h);
        for dx in 0..dst_w {
            let sx0 = (dx as usize * src_w) / dst_w as usize;
            let sx1 = (((dx + 1) as usize * src_w) / dst_w as usize).max(sx0 + 1).min(src_w);
            let mut dark_hits = 0usize;
            let mut count = 0usize;
            let step_y = ((sy1 - sy0) / 4).max(1);
            let step_x = ((sx1 - sx0) / 4).max(1);
            let mut y = sy0;
            while y < sy1 {
                let row_off = y * stride;
                let mut x = sx0;
                while x < sx1 {
                    let byte_idx = row_off + (x >> 3);
                    if byte_idx < buf.len() {
                        let bit = (buf[byte_idx] >> (7 - (x & 7))) & 1;
                        if bit != 0 {
                            dark_hits += 1;
                        }
                        count += 1;
                    }
                    x += step_x;
                }
                y += step_y;
            }
            total_black += dark_hits as u64;
            total_sampled += count as u64;
            // Preserve thin grid lines: if >= 18% of sampled 1-bit pixels are dark, draw dark pixel
            let shade = if count == 0 {
                255u8
            } else if dark_hits * 100 >= count * 18 {
                let ratio = (dark_hits as f32) / (count as f32);
                ((1.0 - ratio.min(1.0) * 0.92) * 255.0) as u8
            } else {
                255u8
            };
            img.put_pixel(dx, dy, Luma([shade]));
        }
    }

    let coverage = if total_sampled > 0 {
        (total_black as f64) / (total_sampled as f64) * 100.0
    } else {
        0.0
    };
    let toner_est = (coverage * 0.045 + 0.05).max(0.05);
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .map_err(|e| format!("Ошибка кодирования PNG-превью: {e}"))?;
    Ok((out.into_inner(), (toner_est * 100.0).round() / 100.0))
}

async fn post_preview_capt(
    Json(req): Json<PreviewCaptRequest>,
) -> impl IntoResponse {
    let is_pdf = req.file_bytes.starts_with(b"%PDF")
        || req
            .file_name
            .as_deref()
            .map(|n| n.to_ascii_lowercase().ends_with(".pdf"))
            .unwrap_or(false);
    let total_pages: u32 = if is_pdf {
        crate::raster::pdf::count_pdf_pages(&req.file_bytes).unwrap_or(1)
    } else {
        1
    };
    let page_num = req.page.clamp(1, total_pages as i32);
    let mut prof = PrintProfile::from_preset(capt_core::PrintPreset::from_u8(req.preset.max(0) as u8));
    prof.threshold = req.threshold.clamp(40, 235);
    if req.grid_boost {
        prof.threshold = prof.threshold.max(195);
        prof.toner_density = 15;
        prof.toner_save = false;
    }

    let pages = match UniversalDocumentRenderer::render_async(
        &req.file_bytes,
        &prof,
        None,
        req.file_name.as_deref(),
        &[(page_num, page_num)],
        1,
    )
    .await
    {
        Ok(p) => p,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "error": e }))).into_response(),
    };

    let Some(first) = pages.first() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Выбранная страница отсутствует в документе." })),
        )
            .into_response();
    };

    let (png_bytes, toner_est) = match render_mono_page_to_png_preview(first, 360, 508) {
        Ok(v) => v,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "error": e }))).into_response(),
    };

    let png_b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
    Json(serde_json::json!({
        "pngBase64": png_b64,
        "page": page_num,
        "totalPages": total_pages,
        "tonerEstimatePercent": toner_est,
        "width": 360,
        "height": 508,
        "threshold": prof.threshold,
    }))
    .into_response()
}

async fn get_ui_prefs(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = state.config_store.load();
    Json(serde_json::json!({
        "ui": cfg.ui,
        "window": cfg.window,
    }))
}

async fn post_ui_prefs(
    State(state): State<Arc<AppState>>,
    Json(req): Json<UiPrefsPostRequest>,
) -> impl IntoResponse {
    let updated = state.config_store.update(|cfg| {
        if let Some(ref th) = req.theme {
            cfg.ui.theme = if th.eq_ignore_ascii_case("light") {
                "light".to_string()
            } else {
                "dark".to_string()
            };
        }
        if let Some(v) = req.toast_enabled {
            cfg.ui.toast_enabled = v;
        }
        if let Some(v) = req.taskbar_progress {
            cfg.ui.taskbar_progress = v;
        }
        if let Some(w) = req.window {
            cfg.window = w;
        }
    });
    Json(serde_json::json!({
        "saved": true,
        "ui": updated.ui,
        "window": updated.window,
    }))
}
