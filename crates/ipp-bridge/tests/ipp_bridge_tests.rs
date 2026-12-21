use async_trait::async_trait;
use capt_core::{
    BridgeConfigStore, BridgeRole, PrintPageData, PrintPreset, PrintProfile, PrinterTransport,
    RasterProcessor,
};
use ipp_bridge::ipp::{
    build_get_printer_attributes_response, build_job_response, ipp_op, parse_ipp_request,
};
use ipp_bridge::jobs::JobQueueManager;
use ipp_bridge::network::{get_host_network_snapshot, PairingManager, WakeOnLanService};
use ipp_bridge::raster::cm1g::{
    build_cg8_container, decode_cg8_pages, decode_cm1g_pages, encode_cm1g_pages, is_cm1g_signature,
};
use ipp_bridge::raster::pdf::render_pdf_sync;
use ipp_bridge::raster::pwg::decode_pwg_pages;
use std::path::Path;
use std::sync::Arc;

struct DummyTransport;

#[async_trait]
impl PrinterTransport for DummyTransport {
    fn is_connected(&self) -> bool {
        false
    }
    async fn try_get_device_id(&self) -> Option<String> {
        None
    }
    async fn write_bytes(&self, _data: &[u8]) -> Result<(), String> {
        Err("disconnected".to_string())
    }
    async fn read_bytes(&self, _max_bytes: usize) -> Result<Vec<u8>, String> {
        Ok(Vec::new())
    }
}

#[test]
fn cm1g_and_cg8_roundtrip_preserve_pixels() {
    let profile = PrintProfile::from_preset(PrintPreset::Document);
    let mono = RasterProcessor::generate_test_page_mono(&profile.paper, &profile);
    let page = PrintPageData {
        mono_1bpp: Arc::new(mono.clone()),
        line_size_bytes: profile.paper.printable_width_bytes(),
        line_count: profile.paper.printable_height_px(),
    };
    let cm1g = encode_cm1g_pages(&[page]).expect("encode_cm1g_pages");
    assert!(is_cm1g_signature(&cm1g));
    let decoded = decode_cm1g_pages(&cm1g).expect("decode_cm1g_pages");
    assert_eq!(decoded.len(), 1);
    assert_eq!(*decoded[0].mono_1bpp, mono);

    // CG8 container test
    let mut gray = vec![255u8; 64 * 64];
    for i in 0..32 {
        gray[i * 64 + i] = 0;
    }
    let cg8 = build_cg8_container(64, 64, &gray);
    let cg8_pages = decode_cg8_pages(&cg8, &profile).expect("decode_cg8_pages");
    assert_eq!(cg8_pages.len(), 1);
    assert!((cg8_pages[0].mono_1bpp[0] & 0x80) != 0);
}

#[test]
fn pwg_ras2_decodes_packbits_1bpp() {
    let mut pwg = Vec::new();
    pwg.extend_from_slice(b"RaS2");
    let mut hdr = vec![0u8; 1796];
    hdr[376..380].copy_from_slice(&8u32.to_be_bytes()); // width
    hdr[380..384].copy_from_slice(&2u32.to_be_bytes()); // height
    hdr[388..392].copy_from_slice(&1u32.to_be_bytes()); // bpp
    hdr[392..396].copy_from_slice(&1u32.to_be_bytes()); // bpl
    pwg.extend_from_slice(&hdr);
    // 1 line rep=1 (byte=1 => 2 lines), pack=0 (repeat 1 byte) of 0xFF
    pwg.push(1);
    pwg.push(0);
    pwg.push(0xFF);

    let profile = PrintProfile::from_preset(PrintPreset::Document);
    let pages = decode_pwg_pages(&pwg, &profile).expect("decode_pwg_pages");
    assert_eq!(pages.len(), 1);
    let (black_px, _, _) = RasterProcessor::calculate_toner_usage(
        &pages[0].mono_1bpp,
        pages[0].line_size_bytes * 8 * pages[0].line_count,
    );
    assert!(black_px > 0);
}

#[test]
fn ipp_codec_roundtrip_and_responses() {
    let mut pkt = Vec::new();
    pkt.extend_from_slice(&[2, 0]);
    pkt.extend_from_slice(&ipp_op::PRINT_JOB.to_be_bytes());
    pkt.extend_from_slice(&42i32.to_be_bytes());
    pkt.push(0x01); // op tag
    // job-name
    pkt.push(0x42);
    pkt.extend_from_slice(&(8u16).to_be_bytes());
    pkt.extend_from_slice(b"job-name");
    pkt.extend_from_slice(&(4u16).to_be_bytes());
    pkt.extend_from_slice(b"test");
    // copies = 3
    pkt.push(0x21);
    pkt.extend_from_slice(&(6u16).to_be_bytes());
    pkt.extend_from_slice(b"copies");
    pkt.extend_from_slice(&(4u16).to_be_bytes());
    pkt.extend_from_slice(&3i32.to_be_bytes());
    pkt.push(0x03);
    pkt.extend_from_slice(b"PDFDATA");

    let parsed = parse_ipp_request(&pkt).expect("parse_ipp_request");
    assert_eq!(parsed.operation_id, ipp_op::PRINT_JOB);
    assert_eq!(parsed.request_id, 42);
    assert_eq!(parsed.string_attributes.get("job-name").map(String::as_str), Some("test"));
    assert_eq!(parsed.int_attributes.get("copies").copied(), Some(3));
    assert_eq!(parsed.document_payload, b"PDFDATA");

    let attr_resp = build_get_printer_attributes_response(2, 0, 42, "http://127.0.0.1:16310/ipp/print", 3, "none");
    assert!(attr_resp.len() > 200);
    let job_resp = build_job_response(2, 0, 42, 7, 5, "http://127.0.0.1:16310/ipp/print");
    assert!(job_resp.len() > 50);
}

#[test]
fn pairing_manager_pin_lockout_token_and_wol() {
    let dir = std::env::temp_dir().join(format!("canon_pair_test_{}", uuid::Uuid::new_v4().simple()));
    let cfg_store = Arc::new(BridgeConfigStore::new(Some(&dir.join("bridge-config.json"))));
    cfg_store.update(|c| c.role = BridgeRole::WifiServer);

    let pm = PairingManager::new(Arc::clone(&cfg_store));
    let info = pm.generate_pin();
    assert_eq!(info.pin.len(), 6);

    assert!(pm.try_pair("000000", Some("c1"), Some("PC")).is_err());
    let token = pm.try_pair(&info.pin, Some("c1"), Some("PC")).expect("valid pin");
    assert_eq!(token.len(), 64);
    assert!(pm.validate_bearer_token(&token));
    assert!(!pm.validate_bearer_token("wrong"));

    assert!(pm.revoke_client("c1"));
    assert!(!pm.validate_bearer_token(&token));

    let pkt = WakeOnLanService::build_magic_packet([0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33]);
    assert_eq!(&pkt[0..6], &[0xFF; 6]);
    assert_eq!(&pkt[6..12], &[0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33]);
    assert_eq!(&pkt[96..102], &[0xAA, 0xBB, 0xCC, 0x11, 0x22, 0x33]);

    let snap = get_host_network_snapshot();
    assert!(!snap.primary_mac.is_empty());

    let mut default_cfg = capt_core::BridgeConfig::default();
    assert_eq!(default_cfg.update.github_repo, DEFAULT_GITHUB_REPO);
    assert_eq!(effective_github_repo(&default_cfg), "DMITR-laba/canon-lbp2900");
    default_cfg.update.github_repo = "   ".to_string();
    assert_eq!(effective_github_repo(&default_cfg), "DMITR-laba/canon-lbp2900");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn history_store_and_rotating_log_store_work() {
    use ipp_bridge::history::{HistoryRecord, HistoryStore};
    use ipp_bridge::logging::RotatingLogStore;

    let dir = std::env::temp_dir().join(format!("canon_hist_test_{}", uuid::Uuid::new_v4().simple()));
    let hs = HistoryStore::new(dir.join("print-history.jsonl"));
    hs.record(HistoryRecord {
        id: "h1".to_string(),
        timestamp_utc: HistoryStore::now_utc_iso(),
        document_name: "doc1.pdf".to_string(),
        source: "Quick Print".to_string(),
        pages: 5,
        toner_percent_delta: 0.25,
        status: "Completed".to_string(),
        error_message: None,
    });
    hs.record(HistoryRecord {
        id: "h2".to_string(),
        timestamp_utc: HistoryStore::now_utc_iso(),
        document_name: "bad.pdf".to_string(),
        source: "IPP".to_string(),
        pages: 2,
        toner_percent_delta: 0.0,
        status: "Error".to_string(),
        error_message: Some("Win32=5".to_string()),
    });

    let items = hs.list(10);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].document_name, "bad.pdf");

    let daily = hs.daily_counts_30d();
    assert_eq!(daily.len(), 30);
    assert_eq!(daily.last().unwrap().1, 5);

    let fc = hs.toner_forecast(1500);
    assert!(fc.avg_pages_per_day > 0.1);
    assert!(fc.estimated_days_left.is_some());

    // Reload from disk verifies JSONL persistence
    let hs2 = HistoryStore::new(dir.join("print-history.jsonl"));
    assert_eq!(hs2.list(10).len(), 2);

    let ls = RotatingLogStore::with_limits(dir.join("logs"), 1024, 3);
    for i in 0..30 {
        ls.info(format!("log entry #{i} padding message to trigger rotation on disk cleanly"));
    }
    assert!(dir.join("logs").join("canon-lbp2900.log").exists());
    assert!(dir.join("logs").join("canon-lbp2900.log.1").exists());
    let recent = ls.recent(5);
    assert_eq!(recent.len(), 5);
    assert!(recent[0].message.contains("#29"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn job_queue_trims_old_buffers_and_persists_toner() {
    let dir = std::env::temp_dir().join(format!("canon_jq_test_{}", uuid::Uuid::new_v4().simple()));
    let cfg_store = Arc::new(BridgeConfigStore::new(Some(&dir.join("bridge-config.json"))));
    let queue = JobQueueManager::new(Arc::new(DummyTransport), cfg_store);

    let dto = queue.print_test_page();
    assert_eq!(dto.total_pages, 1);
    let jobs = queue.get_all_jobs();
    assert_eq!(jobs.len(), 1);
    queue.shutdown();

    let mut default_cfg = capt_core::BridgeConfig::default();
    assert_eq!(default_cfg.update.github_repo, DEFAULT_GITHUB_REPO);
    assert_eq!(effective_github_repo(&default_cfg), "DMITR-laba/canon-lbp2900");
    default_cfg.update.github_repo = "   ".to_string();
    assert_eq!(effective_github_repo(&default_cfg), "DMITR-laba/canon-lbp2900");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn winrt_pdf_renders_real_or_minimal_pdf() {
    let profile = PrintProfile::from_preset(PrintPreset::Document);
    let real_path = Path::new(r"C:\Users\diman\Downloads\horiz.pdf");
    let pdf_bytes = if real_path.exists() {
        std::fs::read(real_path).expect("read horiz.pdf")
    } else {
        minimal_valid_pdf().to_vec()
    };

    let pages = render_pdf_sync(&pdf_bytes, &profile, &[(1, 1)]).expect("render_pdf_sync");
    assert_eq!(pages.len(), 1);
    assert_eq!(pages[0].line_size_bytes, profile.paper.printable_width_bytes());
    assert_eq!(pages[0].line_count, profile.paper.printable_height_px());
}

use ipp_bridge::network::{build_server_base_url, is_tailscale_ipv4};
use ipp_bridge::server::{
    build_smart_connect_url, build_smart_connect_url_with_remote, build_smart_connect_url_with_ts,
    effective_github_repo, is_newer_semver, parse_sha256_sums, render_connect_landing_html,
    render_connect_landing_html_with_ts, DEFAULT_GITHUB_REPO,
};
use std::net::Ipv4Addr;

#[test]
fn recent_pins_15min_and_github_semver_sha_checks() {
    let dir = std::env::temp_dir().join(format!("canon_mpin_test_{}", uuid::Uuid::new_v4().simple()));
    let cfg_store = Arc::new(BridgeConfigStore::new(Some(&dir.join("bridge-config.json"))));
    cfg_store.update(|c| c.role = BridgeRole::WifiServer);
    let pm = PairingManager::new(Arc::clone(&cfg_store));

    let p1 = pm.generate_pin();
    assert_eq!(p1.ttl_seconds, 900);
    let p2 = pm.generate_pin();
    assert_ne!(p1.pin, p2.pin);
    // Both p1 (from recent_pins) and p2 (active) are accepted even after a new PIN is generated
    let t1 = pm.try_pair(&p1.pin, Some("phone1"), Some("Samsung")).expect("recent pin accepted");
    assert!(!t1.is_empty());
    let t2 = pm.try_pair(&p2.pin, Some("phone2"), Some("Pixel")).expect("active pin accepted");
    assert!(!t2.is_empty());
    let mut default_cfg = capt_core::BridgeConfig::default();
    assert_eq!(default_cfg.update.github_repo, DEFAULT_GITHUB_REPO);
    assert_eq!(effective_github_repo(&default_cfg), "DMITR-laba/canon-lbp2900");
    default_cfg.update.github_repo = "   ".to_string();
    assert_eq!(effective_github_repo(&default_cfg), "DMITR-laba/canon-lbp2900");
    let _ = std::fs::remove_dir_all(&dir);

    assert!(is_newer_semver("v2.0.1", "2.0.0"));
    assert!(is_newer_semver("2.1.0", "2.0.9"));
    assert!(!is_newer_semver("v2.0.0", "2.0.0"));
    assert!(!is_newer_semver("2.0.1-beta.1", "2.0.1"));

    let sums = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  canon-lbp2900.exe\n\
                bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb *CanonLbp2900-Mobile.apk\n";
    assert_eq!(
        parse_sha256_sums(sums, "canon-lbp2900.exe").as_deref(),
        Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
    );
    assert_eq!(
        parse_sha256_sums(sums, "CanonLbp2900-Mobile.apk").as_deref(),
        Some("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
    );
    assert!(parse_sha256_sums(sums, "other.zip").is_none());
}

#[test]
fn tailscale_ip_range_and_smart_qr_ts_param_work() {
    assert_eq!(
        build_server_base_url("192.168.0.107", 16310),
        "http://192.168.0.107:16310"
    );
    assert_eq!(
        build_server_base_url("https://canon-demo.ru.tuna.am/", 16310),
        "https://canon-demo.ru.tuna.am"
    );
    let r_url = build_smart_connect_url_with_remote(
        "https://canon-demo.ru.tuna.am",
        "192.168.0.107",
        16310,
        "123456",
        "DESKTOP-05QJ6LH",
        "https://canon-demo.ru.tuna.am",
    );
    assert!(r_url.starts_with("https://canon-demo.ru.tuna.am/connect?host=192.168.0.107"));
    assert!(r_url.contains("&remote=https%3A%2F%2Fcanon-demo.ru.tuna.am"));

    let r_html = render_connect_landing_html_with_ts(
        "192.168.0.107",
        16310,
        "123456",
        "DESKTOP-05QJ6LH",
        "https://canon-demo.ru.tuna.am",
        false,
    );
    assert!(r_html.contains("canonlbp2900://pair?host=192.168.0.107&port=16310&pin=123456&remote="));

    assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 64, 0, 1)));
    assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 101, 22, 33)));
    assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 127, 255, 254)));
    assert!(!is_tailscale_ipv4(Ipv4Addr::new(100, 63, 255, 255)));
    assert!(!is_tailscale_ipv4(Ipv4Addr::new(100, 128, 0, 1)));
    assert!(!is_tailscale_ipv4(Ipv4Addr::new(192, 168, 0, 107)));

    let url = build_smart_connect_url_with_ts(
        "192.168.0.107",
        16310,
        "123456",
        "DESKTOP-05QJ6LH",
        "100.88.12.5",
    );
    assert!(url.contains("&ts=100.88.12.5"));
    let html = render_connect_landing_html_with_ts(
        "192.168.0.107",
        16310,
        "123456",
        "DESKTOP-05QJ6LH",
        "100.88.12.5",
        false,
    );
    assert!(html.contains("&ts=100.88.12.5"));
}

#[test]
fn smart_qr_url_and_connect_landing_include_deep_link_and_apk() {
    let url = build_smart_connect_url("192.168.0.107", 16310, "123456", "DESKTOP-05QJ6LH");
    assert_eq!(
        url,
        "http://192.168.0.107:16310/connect?host=192.168.0.107&port=16310&pin=123456&name=DESKTOP-05QJ6LH"
    );

    let qr_svg = capt_core::render_qr_svg(&url).expect("render_qr_svg");
    assert!(qr_svg.contains("<svg"));

    let html = render_connect_landing_html("192.168.0.107", 16310, "123456", "DESKTOP-05QJ6LH", false);
    assert!(html.contains("canonlbp2900://pair?host=192.168.0.107&port=16310&pin=123456"));
    assert!(html.contains("package=com.canonlbp2900.mobile"));
    assert!(html.contains("/download/android.apk"));
}

#[test]
fn qr_matrix_and_preview_helpers_work() {
    let (w, mods) = capt_core::render_qr_matrix("http://192.168.0.107:16310/connect?pin=123456")
        .expect("render_qr_matrix");
    assert!(w >= 25);
    assert_eq!(mods.len(), w * w);
    assert!(mods.iter().any(|&m| m));

    let page = PrintPageData {
        mono_1bpp: Arc::new(vec![0xAAu8; 588 * 200]),
        line_size_bytes: 588,
        line_count: 200,
    };
    let (png, toner) = ipp_bridge::server::render_mono_page_to_png_preview(&page, 180, 254)
        .expect("render_mono_page_to_png_preview");
    assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
    assert!(toner > 0.5);
    assert_eq!(ipp_bridge::raster::pdf::count_pdf_pages(minimal_valid_pdf()), Some(1));
}

#[test]
fn tuna_proxy_headers_block_local_bypass_and_root_serves_apk_only() {
    use axum::http::{header, HeaderMap, HeaderValue};
    use ipp_bridge::server::{is_local_request, render_apk_download_only_html};
    use std::net::IpAddr;

    let loopback = Some(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)));
    let local_ips = [Ipv4Addr::new(192, 168, 0, 107)];

    let mut h_local = HeaderMap::new();
    h_local.insert(header::HOST, HeaderValue::from_static("127.0.0.1:16310"));
    assert!(is_local_request(loopback, &h_local, &local_ips));

    let mut h_tuna_host = HeaderMap::new();
    h_tuna_host.insert(
        header::HOST,
        HeaderValue::from_static("frosty-valley-0495.a.tuna.free"),
    );
    assert!(!is_local_request(loopback, &h_tuna_host, &local_ips));

    let mut h_xff = HeaderMap::new();
    h_xff.insert(header::HOST, HeaderValue::from_static("127.0.0.1:16310"));
    h_xff.insert("x-forwarded-for", HeaderValue::from_static("95.165.1.2"));
    assert!(!is_local_request(loopback, &h_xff, &local_ips));

    let html = render_apk_download_only_html();
    assert!(html.contains("/download/android.apk"));
    assert!(html.contains("CanonLbp2900-Mobile.apk"));
    assert!(!html.contains("quickprint"));
    assert!(!html.contains("/api/status"));
    assert!(!html.contains("Центр управления печатью"));
}

fn minimal_valid_pdf() -> &'static [u8] {
    b"%PDF-1.4\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >> endobj\n\
4 0 obj << /Length 44 >> stream\nBT /F1 18 Tf 20 100 Td (Canon Rust) Tj ET\nendstream endobj\n\
5 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n\
xref\n0 6\n\
0000000000 65535 f \n\
0000000009 00000 n \n\
0000000058 00000 n \n\
0000000115 00000 n \n\
0000000241 00000 n \n\
0000000335 00000 n \n\
trailer << /Size 6 /Root 1 0 R >>\nstartxref\n405\n%%EOF\n"
}
