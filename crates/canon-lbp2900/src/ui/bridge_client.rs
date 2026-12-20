use reqwest::blocking::{multipart, Client};
use serde::Deserialize;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
}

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

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyItem {
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub pages: u32,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForecastSnapshot {
    #[serde(default)]
    pub avg_pages_per_day: f64,
    #[serde(default)]
    pub estimated_days_left: Option<u32>,
}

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

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogsSnapshot {
    #[serde(default)]
    pub entries: Vec<LogItem>,
    #[serde(default)]
    pub log_file: String,
}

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

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrInfoSnapshot {
    #[serde(default)]
    pub pin: Option<String>,
    #[serde(default)]
    pub connect_url: Option<String>,
    #[serde(default)]
    pub local_ip: Option<String>,
    #[serde(default)]
    pub remote_url: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UiSnapshot {
    pub online: bool,
    pub status: StatusSnapshot,
    pub jobs: Vec<JobItem>,
    pub history: HistorySnapshot,
    pub logs: LogsSnapshot,
    pub update_cfg: UpdateConfigSnapshot,
    pub update_check: Option<UpdateCheckSnapshot>,
    pub qr_info: QrInfoSnapshot,
    pub last_notice: Option<String>,
}

pub struct BridgeClient {
    base_url: String,
    client: Client,
    pub snapshot: Arc<Mutex<UiSnapshot>>,
}

impl BridgeClient {
    pub fn new(port: u16) -> Arc<Self> {
        let client = Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(6))
            .build()
            .expect("reqwest blocking client");
        Arc::new(Self {
            base_url: format!("http://127.0.0.1:{port}"),
            client,
            snapshot: Arc::new(Mutex::new(UiSnapshot::default())),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn refresh_once(&self) -> (Option<u64>, Option<(String, String)>) {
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

        let qr_res = self
            .client
            .get(format!("{}/api/wifi/qr-info", self.base_url))
            .send()
            .and_then(|r| r.json::<QrInfoSnapshot>());

        let mut guard = self.snapshot.lock().unwrap();
        let prev_health = guard.status.health.clone();
        let prev_waiting_duplex = guard.jobs.iter().any(|j| j.status == "WaitingDuplexFlip");

        if let Ok(st) = status_res {
            guard.online = true;
            if !prev_health.is_empty() && prev_health != st.health {
                match st.health.as_str() {
                    "NoPaper" => toast = Some(("Canon LBP2900".into(), "Нет бумаги в лотке".into())),
                    "CoverOpen" => toast = Some(("Canon LBP2900".into(), "Открыта крышка картриджа".into())),
                    "PaperJam" => toast = Some(("Canon LBP2900".into(), "Замятие бумаги".into())),
                    _ => {}
                }
            }
            guard.status = st;
        } else {
            guard.online = false;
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
            guard.update_cfg = u;
        }
        if let Ok(q) = qr_res {
            guard.qr_info = q;
        }

        (taskbar_pct, toast)
    }

    pub fn set_notice(&self, msg: impl Into<String>) {
        self.snapshot.lock().unwrap().last_notice = Some(msg.into());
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

    pub fn save_profile(&self, preset: i32, toner_save: bool, manual_duplex: bool, n_up: i32) -> Result<(), String> {
        let body = serde_json::json!({
            "preset": preset,
            "tonerSave": toner_save,
            "manualDuplex": manual_duplex,
            "nUp": n_up,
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

    pub fn wake_server(&self) -> Result<(), String> {
        self.client
            .post(format!("{}/api/wifi/wol-test", self.base_url))
            .send()
            .map_err(|e| e.to_string())?;
        self.set_notice("Wake-on-LAN пакеты отправлены");
        Ok(())
    }

    pub fn print_file(&self, path: &Path, copies: u32, page_ranges: &str, n_up: i32, preset: i32, manual_duplex: bool, toner_save: bool) -> Result<(), String> {
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("document.pdf")
            .to_string();
        let bytes = std::fs::read(path).map_err(|e| format!("Не удалось прочитать файл: {e}"))?;
        let part = multipart::Part::bytes(bytes).file_name(file_name.clone());
        let form = multipart::Form::new()
            .part("file", part)
            .text("copies", copies.max(1).to_string())
            .text("pageRanges", page_ranges.trim().to_string())
            .text("nUp", n_up.to_string())
            .text("preset", preset.to_string())
            .text("manualDuplex", manual_duplex.to_string())
            .text("tonerSave", toner_save.to_string());
        let resp = self
            .client
            .post(format!("{}/api/quickprint-file", self.base_url))
            .multipart(form)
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
