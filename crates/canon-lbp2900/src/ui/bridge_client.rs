use base64::Engine as _;
use canon_view_logic::{select_route, RouteState, RttSample};
use image::{ImageFormat, Rgb, RgbImage};
use reqwest::blocking::Client;
use serde::Deserialize;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_RTT_SAMPLES: usize = 60;

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusSnapshot {
    #[serde(default)]
    pub health: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub host_name: String,
    #[serde(default)]
    pub mac_address: String,
    #[serde(default)]
    pub remote_host_name: Option<String>,
    #[serde(default)]
    pub remote_ip: Option<String>,
    #[serde(default)]
    pub remote_url: Option<String>,
    #[serde(default)]
    pub server_online: bool,
    #[serde(default)]
    pub buffered_count: i32,
    #[serde(default)]
    pub pages_today: i32,
    #[serde(default)]
    pub pages_session: i32,
    #[serde(default)]
    pub toner_remaining_percent: i32,
    #[serde(default)]
    pub toner_remaining_pages: i32,
    #[serde(default)]
    pub toner_physical_pages: i32,
    #[serde(default)]
    pub profile: ProfileSnapshot,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSnapshot {
    #[serde(default)]
    pub preset: i32,
    #[serde(default)]
    pub toner_save: bool,
    #[serde(default)]
    pub manual_duplex: bool,
    #[serde(default)]
    pub n_up: i32,
    #[serde(default)]
    pub threshold: i32,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JobItem {
    #[serde(default)]
    pub id: i32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub total_pages: i32,
    #[serde(default)]
    pub current_page: i32,
    #[serde(default)]
    pub progress_percent: i32,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub is_manual_duplex: bool,
    #[serde(default)]
    pub source_host: Option<String>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryItem {
    #[serde(default)]
    pub timestamp_utc: String,
    #[serde(default)]
    pub document_name: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub pages: u32,
    #[serde(default)]
    pub toner_percent_delta: f64,
    #[serde(default)]
    pub status: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyItem {
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub pages: u32,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForecastSnapshot {
    #[serde(default)]
    pub avg_pages_per_day: f64,
    #[serde(default)]
    pub estimated_days_left: Option<u32>,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySnapshot {
    #[serde(default)]
    pub records: Vec<HistoryItem>,
    #[serde(default)]
    pub daily30d: Vec<DailyItem>,
    #[serde(default)]
    pub forecast: ForecastSnapshot,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogItem {
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub level: String,
    #[serde(default)]
    pub message: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsSnapshot {
    #[serde(default)]
    pub entries: Vec<LogItem>,
    #[serde(default)]
    pub log_file: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateConfigSnapshot {
    #[serde(default)]
    pub current_version: String,
    #[serde(default)]
    pub github_repo: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub auto_check: bool,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckSnapshot {
    #[serde(default)]
    pub current_version: String,
    #[serde(default)]
    pub tag_name: String,
    #[serde(default)]
    pub update_available: bool,
    #[serde(default)]
    pub has_exe_asset: bool,
    #[serde(default)]
    pub has_apk_asset: bool,
    #[serde(default)]
    pub has_sha256_sums: bool,
    #[serde(default)]
    pub changelog: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrInfoSnapshot {
    #[serde(default)]
    pub pin: Option<String>,
    #[serde(default, alias = "url")]
    pub connect_url: Option<String>,
    #[serde(default, alias = "serverIp")]
    pub local_ip: Option<String>,
    #[serde(default)]
    pub remote_url: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub ttl_seconds: i64,
}

#[derive(Debug, Clone)]
pub struct UiSnapshot {
    pub online: bool,
    pub status: StatusSnapshot,
    pub jobs: Vec<JobItem>,
    pub history: HistorySnapshot,
    pub logs: LogsSnapshot,
    pub update_cfg: UpdateConfigSnapshot,
    pub update_check: Option<UpdateCheckSnapshot>,
    pub qr_info: QrInfoSnapshot,
    pub rtt_history: Vec<RttSample>,
    pub last_lan_ms: Option<u32>,
    pub last_tuna_ms: Option<u32>,
    pub active_route: RouteState,
    pub last_notice: Option<String>,
}

impl Default for UiSnapshot {
    fn default() -> Self {
        Self {
            online: false,
            status: StatusSnapshot::default(),
            jobs: Vec::new(),
            history: HistorySnapshot::default(),
            logs: LogsSnapshot::default(),
            update_cfg: UpdateConfigSnapshot::default(),
            update_check: None,
            qr_info: QrInfoSnapshot::default(),
            rtt_history: Vec::new(),
            last_lan_ms: None,
            last_tuna_ms: None,
            active_route: RouteState::LocalUsb,
            last_notice: None,
        }
    }
}

pub fn encode_qr_png(text: &str, scale: u32) -> Result<Vec<u8>, String> {
    let (w, mods) = capt_core::render_qr_matrix(text)?;
    let s = scale.max(2);
    let px_w = (w as u32) * s;
    let mut img = RgbImage::from_pixel(px_w, px_w, Rgb([255, 255, 255]));
    for y in 0..w {
        for x in 0..w {
            if mods[y * w + x] {
                let x0 = (x as u32) * s;
                let y0 = (y as u32) * s;
                for dy in 0..s {
                    for dx in 0..s {
                        img.put_pixel(x0 + dx, y0 + dy, Rgb([20, 22, 28]));
                    }
                }
            }
        }
    }
    let mut out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png)
        .map_err(|e| format!("QR PNG error: {e}"))?;
    Ok(out.into_inner())
}

pub struct BridgeClient {
    base_url: String,
    client: Client,
    probe_client: Client,
    poll_tick: Mutex<u64>,
    auto_checked_once: Mutex<bool>,
    qr_mode: Mutex<String>,
    no_paper_toast_streak: Mutex<u8>,
    pub snapshot: Arc<Mutex<UiSnapshot>>,
}

impl BridgeClient {
    pub fn new(port: u16) -> Arc<Self> {
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(6))
            .build()
            .expect("reqwest blocking client");
        let probe_client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_millis(1200))
            .build()
            .expect("reqwest probe client");
        Arc::new(Self {
            base_url: format!("http://127.0.0.1:{port}"),
            client,
            probe_client,
            poll_tick: Mutex::new(0),
            auto_checked_once: Mutex::new(false),
            qr_mode: Mutex::new("remote".to_string()),
            no_paper_toast_streak: Mutex::new(0),
            snapshot: Arc::new(Mutex::new(UiSnapshot::default())),
        })
    }

    pub fn set_qr_mode(&self, mode: &str) {
        let norm = if mode.eq_ignore_ascii_case("lan") {
            "lan"
        } else {
            "remote"
        };
        *self.qr_mode.lock().unwrap_or_else(|e| e.into_inner()) = norm.to_string();
        if let Ok(q) = self
            .client
            .get(format!("{}/api/wifi/qr-info?mode={norm}", self.base_url))
            .send()
            .and_then(|r| r.json::<QrInfoSnapshot>())
        {
            self.snapshot.lock().unwrap_or_else(|e| e.into_inner()).qr_info = q;
        }
    }

    #[allow(dead_code)]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    fn probe_url_rtt(&self, url: &str) -> Option<u32> {
        let t0 = Instant::now();
        match self.probe_client.get(url).send() {
            Ok(resp) if resp.status().is_success() => Some(t0.elapsed().as_millis().max(1) as u32),
            _ => None,
        }
    }

    pub fn refresh_once(&self) -> (Option<u64>, Option<(String, String)>) {
        let tick = {
            let mut g = self.poll_tick.lock().unwrap();
            *g = g.wrapping_add(1);
            *g
        };

        let mut toast: Option<(String, String)> = None;
        let status_res = self
            .client
            .get(format!("{}/api/status", self.base_url))
            .send()
            .and_then(|r| r.json::<StatusSnapshot>());

        let jobs_res = self
            .client
            .get(format!("{}/api/jobs", self.base_url))
            .send()
            .and_then(|r| r.json::<Vec<JobItem>>());

        let hist_res = self
            .client
            .get(format!("{}/api/history", self.base_url))
            .send()
            .and_then(|r| r.json::<HistorySnapshot>());

        let logs_res = self
            .client
            .get(format!("{}/api/logs", self.base_url))
            .send()
            .and_then(|r| r.json::<LogsSnapshot>());

        let upd_res = self
            .client
            .get(format!("{}/api/update/config", self.base_url))
            .send()
            .and_then(|r| r.json::<UpdateConfigSnapshot>());

        let qr_mode_copy = self
            .qr_mode
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let qr_res = if tick == 1 || tick % 6 == 0 {
            Some(
                self.client
                    .get(format!("{}/api/wifi/qr-info?mode={qr_mode_copy}", self.base_url))
                    .send()
                    .and_then(|r| r.json::<QrInfoSnapshot>()),
            )
        } else {
            None
        };

        // Measure LAN / Tuna RTT outside snapshot mutex
        let (role_copy, remote_ip_copy, remote_url_copy, prev_tuna) = {
            let g = self.snapshot.lock().unwrap();
            (
                g.status.role.clone(),
                g.status.remote_ip.clone(),
                g.status.remote_url.clone(),
                g.last_tuna_ms,
            )
        };
        let lan_ms = if role_copy.eq_ignore_ascii_case("WifiClient") {
            remote_ip_copy
                .as_deref()
                .filter(|ip| !ip.trim().is_empty())
                .and_then(|ip| self.probe_url_rtt(&format!("http://{ip}:16310/api/wifi/ping")))
        } else {
            None
        };
        let tuna_ms = if tick == 1 || tick % 5 == 0 {
            remote_url_copy
                .as_deref()
                .filter(|u| !u.trim().is_empty())
                .and_then(|u| self.probe_url_rtt(&format!("{}/api/wifi/ping", u.trim_end_matches('/'))))
        } else {
            prev_tuna
        };

        let mut should_auto_check = false;
        let mut guard = self.snapshot.lock().unwrap();
        let prev_health = guard.status.health.clone();
        let prev_route = guard.active_route;
        let prev_waiting_duplex = guard.jobs.iter().any(|j| j.status == "WaitingDuplexFlip");

        if let Ok(st) = status_res {
            guard.online = true;
            if st.health == "NoPaper" {
                let mut streak = self
                    .no_paper_toast_streak
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                *streak = streak.saturating_add(1);
                if *streak == 2 {
                    toast = Some(("Canon LBP2900".into(), "Нет бумаги в лотке".into()));
                }
            } else {
                *self
                    .no_paper_toast_streak
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = 0;
                if !prev_health.is_empty() && prev_health != st.health {
                    match st.health.as_str() {
                        "CoverOpen" => toast = Some(("Canon LBP2900".into(), "Открыта крышка картриджа".into())),
                        "PaperJam" => toast = Some(("Canon LBP2900".into(), "Замятие бумаги".into())),
                        _ => {}
                    }
                }
            }
            guard.status = st;
        } else {
            guard.online = false;
        }

        let new_route = select_route(&guard.status.role, lan_ms, tuna_ms);
        guard.last_lan_ms = lan_ms;
        guard.last_tuna_ms = tuna_ms;
        guard.active_route = new_route;
        if guard.status.role.eq_ignore_ascii_case("WifiClient") {
            guard.rtt_history.push(RttSample { lan_ms, tuna_ms });
            if guard.rtt_history.len() > MAX_RTT_SAMPLES {
                let excess = guard.rtt_history.len() - MAX_RTT_SAMPLES;
                guard.rtt_history.drain(0..excess);
            }
            if tick > 2 && prev_route == RouteState::Lan && new_route == RouteState::TunaFailover {
                toast = Some((
                    "Auto-Failover".into(),
                    "LAN недоступен — трафик переведён на Tuna HTTPS".into(),
                ));
            }
        }

        let mut taskbar_pct: Option<u64> = None;
        if let Ok(jobs) = jobs_res {
            let now_waiting = jobs.iter().any(|j| j.status == "WaitingDuplexFlip");
            if now_waiting && !prev_waiting_duplex {
                toast = Some((
                    "Ручной дуплекс".into(),
                    "Переверните пачку бумаги и нажмите «Продолжить»".into(),
                ));
            }
            if let Some(active) = jobs.iter().find(|j| j.status == "Printing") {
                taskbar_pct = Some(active.progress_percent.clamp(0, 100) as u64);
            }
            guard.jobs = jobs;
        }
        if let Ok(h) = hist_res {
            guard.history = h;
        }
        if let Ok(l) = logs_res {
            guard.logs = l;
        }
        if let Ok(u) = upd_res {
            if u.auto_check {
                let mut ac = self.auto_checked_once.lock().unwrap();
                if !*ac {
                    *ac = true;
                    should_auto_check = true;
                }
            }
            guard.update_cfg = u;
        }
        if let Some(Ok(q)) = qr_res {
            guard.qr_info = q;
        }
        drop(guard);

        if should_auto_check {
            let _ = self.check_updates();
        }

        (taskbar_pct, toast)
    }

    pub fn set_notice(&self, msg: impl Into<String>) {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_notice = Some(msg.into());
    }

    pub fn clear_notice(&self) {
        self.snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_notice = None;
    }

    pub fn print_test_page(&self) -> Result<(), String> {
        self.client
            .post(format!("{}/api/testpage", self.base_url))
            .send()
            .map_err(|e| e.to_string())?;
        self.set_notice("Пробная страница отправлена в очередь");
        Ok(())
    }

    pub fn cancel_job(&self, id: i32) -> Result<(), String> {
        self.client
            .post(format!("{}/api/jobs/{id}/cancel", self.base_url))
            .send()
            .map_err(|e| e.to_string())?;
        self.set_notice(format!("Задание #{id} отменено"));
        Ok(())
    }

    pub fn continue_duplex(&self) -> Result<(), String> {
        self.client
            .post(format!("{}/api/duplex/continue", self.base_url))
            .send()
            .map_err(|e| e.to_string())?;
        self.set_notice("Печать оборотных сторон продолжена");
        Ok(())
    }

    pub fn save_profile(
        &self,
        preset: i32,
        toner_save: bool,
        manual_duplex: bool,
        n_up: i32,
        threshold: i32,
    ) -> Result<(), String> {
        let body = serde_json::json!({
            "preset": preset,
            "tonerSave": toner_save,
            "manualDuplex": manual_duplex,
            "nUp": n_up,
            "threshold": threshold.clamp(40, 235),
        });
        self.client
            .post(format!("{}/api/profile", self.base_url))
            .json(&body)
            .send()
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn save_ui_prefs(&self, theme: &str, toast_enabled: bool, taskbar_progress: bool) -> Result<(), String> {
        let body = serde_json::json!({
            "theme": theme,
            "toastEnabled": toast_enabled,
            "taskbarProgress": taskbar_progress,
        });
        self.client
            .post(format!("{}/api/ui/prefs", self.base_url))
            .json(&body)
            .send()
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn generate_new_pin(&self) -> Result<(), String> {
        let is_server = self
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status
            .role
            .eq_ignore_ascii_case("WifiServer");
        let qr_mode = self
            .qr_mode
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let qr_url = if is_server {
            let _ = self
                .client
                .post(format!("{}/api/wifi/pin", self.base_url))
                .send()
                .map_err(|e| e.to_string())?;
            format!("{}/api/wifi/qr-info?mode={qr_mode}", self.base_url)
        } else {
            // In WifiClient mode, never mutate role to WifiServer — request a fresh remote PIN instead.
            format!("{}/api/wifi/qr-info?fresh=1&mode={qr_mode}", self.base_url)
        };
        if let Ok(q) = self
            .client
            .get(qr_url)
            .send()
            .and_then(|r| r.json::<QrInfoSnapshot>())
        {
            self.snapshot.lock().unwrap_or_else(|e| e.into_inner()).qr_info = q;
        }
        self.set_notice("PIN и QR-код обновлены (15 мин)");
        Ok(())
    }

    pub fn check_updates(&self) -> Result<UpdateCheckSnapshot, String> {
        let resp = self
            .client
            .get(format!("{}/api/update/check", self.base_url))
            .timeout(Duration::from_secs(15))
            .send()
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        let info = resp.json::<UpdateCheckSnapshot>().map_err(|e| e.to_string())?;
        let notice = if info.update_available {
            format!("Доступно обновление {}", info.tag_name)
        } else {
            format!("Установлена актуальная версия v{}", info.current_version)
        };
        {
            let mut g = self.snapshot.lock().unwrap();
            g.update_check = Some(info.clone());
            g.last_notice = Some(notice);
        }
        Ok(info)
    }

    pub fn apply_update(&self) -> Result<(), String> {
        let resp = self
            .client
            .post(format!("{}/api/update/apply", self.base_url))
            .timeout(Duration::from_secs(90))
            .send()
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("HTTP {}", resp.status()));
        }
        self.set_notice("Обновление установлено, выполняется перезапуск...");
        Ok(())
    }

    pub fn wake_server(&self) -> Result<(), String> {
        self.client
            .post(format!("{}/api/wifi/wol-test", self.base_url))
            .send()
            .map_err(|e| e.to_string())?;
        self.set_notice("Wake-on-LAN пакеты отправлены");
        Ok(())
    }

    pub fn fetch_capt_preview(
        &self,
        path: &Path,
        page: u32,
        threshold: i32,
        grid_boost: bool,
        preset: i32,
    ) -> Result<(Vec<u8>, f64, u32), String> {
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("document.pdf")
            .to_string();
        let bytes = std::fs::read(path).map_err(|e| format!("Не удалось прочитать файл: {e}"))?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let body = serde_json::json!({
            "fileName": file_name,
            "fileBytes": b64,
            "page": page.max(1),
            "threshold": threshold.clamp(40, 235),
            "gridBoost": grid_boost,
            "preset": preset,
        });
        let resp = self
            .client
            .post(format!("{}/api/preview-capt", self.base_url))
            .json(&body)
            .timeout(Duration::from_secs(20))
            .send()
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            let status = resp.status();
            let err_msg = resp
                .json::<serde_json::Value>()
                .ok()
                .and_then(|v| v.get("error").and_then(|s| s.as_str()).map(|s| s.to_string()))
                .unwrap_or_else(|| format!("HTTP {status}"));
            return Err(format!("Ошибка предпросмотра: {err_msg}"));
        }
        let val: serde_json::Value = resp.json().map_err(|e| e.to_string())?;
        let png_b64 = val
            .get("pngBase64")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "Пустой ответ предпросмотра".to_string())?;
        let png_bytes = base64::engine::general_purpose::STANDARD
            .decode(png_b64)
            .map_err(|e| format!("Ошибка декодирования PNG: {e}"))?;
        let toner = val
            .get("tonerEstimatePercent")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let total_pages = val
            .get("totalPages")
            .and_then(|v| v.as_u64())
            .unwrap_or(1)
            .max(1) as u32;
        Ok((png_bytes, toner, total_pages))
    }

    pub fn print_file(
        &self,
        path: &Path,
        copies: u32,
        page_ranges: &str,
        n_up: i32,
        preset: i32,
        threshold: i32,
        manual_duplex: bool,
        toner_save: bool,
    ) -> Result<(), String> {
        let _ = self.save_profile(preset, toner_save, manual_duplex, n_up, threshold);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("document.pdf")
            .to_string();
        let bytes = std::fs::read(path).map_err(|e| format!("Не удалось прочитать файл: {e}"))?;
        let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
        let body = serde_json::json!({
            "fileName": file_name,
            "fileBytes": b64,
            "copies": copies.max(1),
            "pageRanges": if page_ranges.trim().is_empty() { serde_json::Value::Null } else { serde_json::Value::String(page_ranges.trim().to_string()) },
        });
        let resp = self
            .client
            .post(format!("{}/api/quickprint-file", self.base_url))
            .json(&body)
            .timeout(Duration::from_secs(60))
            .send()
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("Ошибка печати: HTTP {}", resp.status()));
        }
        self.set_notice(format!("Отправлено в печать: {file_name}"));
        Ok(())
    }
}
