use crate::history::{HistoryRecord, HistoryStore};
use crate::logging::RotatingLogStore;
use capt_core::{
    BridgeConfigStore, BridgeRole, CaptProgressEvent, Lbp2900Engine, PrintPageData, PrintPreset,
    PrintProfile, PrinterHealthState, PrinterTransport, RasterProcessor,
};
use chrono::{DateTime, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::{oneshot, Notify};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PrintJobStatus {
    Pending,
    Printing,
    WaitingDuplexFlip,
    Completed,
    Cancelled,
    Error,
    WakingServer,
    SendingToServer,
    BufferedOffline,
}

impl fmt::Display for PrintJobStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Pending => "Pending",
            Self::Printing => "Printing",
            Self::WaitingDuplexFlip => "WaitingDuplexFlip",
            Self::Completed => "Completed",
            Self::Cancelled => "Cancelled",
            Self::Error => "Error",
            Self::WakingServer => "WakingServer",
            Self::SendingToServer => "SendingToServer",
            Self::BufferedOffline => "BufferedOffline",
        };
        f.write_str(s)
    }
}

impl PrintJobStatus {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "pending" => Self::Pending,
            "printing" => Self::Printing,
            "waitingduplexflip" | "waiting_duplex_flip" => Self::WaitingDuplexFlip,
            "completed" => Self::Completed,
            "cancelled" | "canceled" => Self::Cancelled,
            "error" => Self::Error,
            "wakingserver" | "waking_server" => Self::WakingServer,
            "sendingtoserver" | "sending_to_server" => Self::SendingToServer,
            "bufferedoffline" | "buffered_offline" => Self::BufferedOffline,
            _ => Self::Pending,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintJobDto {
    pub id: i32,
    pub name: String,
    pub total_pages: i32,
    pub current_page: i32,
    pub progress_percent: i32,
    pub status: String,
    pub message: String,
    pub is_manual_duplex: bool,
    pub copies: i32,
    pub page_ranges: Option<String>,
    pub source_host: Option<String>,
    pub created_at: DateTime<Local>,
}

pub struct PrintJobRecord {
    pub id: i32,
    pub name: String,
    pub pages: Vec<PrintPageData>,
    pub total_pages: i32,
    pub current_page: i32,
    pub progress_percent: i32,
    pub status: PrintJobStatus,
    pub message: String,
    pub is_manual_duplex: bool,
    pub copies: i32,
    pub page_ranges: Option<String>,
    pub source_host: Option<String>,
    pub spool_id: Option<String>,
    pub created_at: DateTime<Local>,
    pub cancelled: Arc<AtomicBool>,
}

impl PrintJobRecord {
    pub fn to_dto(&self) -> PrintJobDto {
        PrintJobDto {
            id: self.id,
            name: self.name.clone(),
            total_pages: self.total_pages,
            current_page: self.current_page,
            progress_percent: self.progress_percent,
            status: self.status.to_string(),
            message: self.message.clone(),
            is_manual_duplex: self.is_manual_duplex,
            copies: self.copies,
            page_ranges: self.page_ranges.clone(),
            source_host: self.source_host.clone(),
            created_at: self.created_at,
        }
    }
}

struct QueueState {
    profile: PrintProfile,
    health: PrinterHealthState,
    status_message: String,
    device_id: Option<String>,
    pages_printed_today: i32,
    pages_printed_session: i32,
    today_date: NaiveDate,
    toner_remaining_percent: i32,
    toner_remaining_pages: i32,
    toner_physical_pages: i32,
    last_poll_at: DateTime<Local>,
    jobs: HashMap<i32, PrintJobRecord>,
    pending_ids: VecDeque<i32>,
    duplex_tx: Option<oneshot::Sender<bool>>,
}

pub struct JobQueueManager {
    transport: Arc<dyn PrinterTransport>,
    config_store: Arc<BridgeConfigStore>,
    engine: Arc<Lbp2900Engine>,
    state: Mutex<QueueState>,
    history_store: Mutex<Option<Arc<HistoryStore>>>,
    log_store: Mutex<Option<Arc<RotatingLogStore>>>,
    next_job_id: AtomicI32,
    worker_notify: Notify,
    shutdown: AtomicBool,
}

impl JobQueueManager {
    pub fn new(transport: Arc<dyn PrinterTransport>, config_store: Arc<BridgeConfigStore>) -> Arc<Self> {
        let cfg = config_store.load();
        let engine = Arc::new(Lbp2900Engine::new(Arc::clone(&transport)));
        let mgr = Arc::new(Self {
            transport,
            config_store,
            engine,
            state: Mutex::new(QueueState {
                profile: PrintProfile::from_preset(PrintPreset::Document),
                health: PrinterHealthState::Disconnected,
                status_message: "Ожидание подключения принтера...".to_string(),
                device_id: None,
                pages_printed_today: 0,
                pages_printed_session: 0,
                today_date: Local::now().date_naive(),
                toner_remaining_percent: cfg.toner.remaining_percent(),
                toner_remaining_pages: cfg.toner.remaining_pages_estimate(),
                toner_physical_pages: cfg.toner.physical_pages_since_reset,
                last_poll_at: Local::now(),
                jobs: HashMap::new(),
                pending_ids: VecDeque::new(),
                duplex_tx: None,
            }),
            history_store: Mutex::new(None),
            log_store: Mutex::new(None),
            next_job_id: AtomicI32::new(1),
            worker_notify: Notify::new(),
            shutdown: AtomicBool::new(false),
        });

        let w = Arc::clone(&mgr);
        tokio::spawn(async move { w.worker_loop().await; });

        let p = Arc::clone(&mgr);
        tokio::spawn(async move { p.status_poll_loop().await; });

        mgr
    }

    pub fn attach_stores(&self, history: Arc<HistoryStore>, logs: Arc<RotatingLogStore>) {
        *self.history_store.lock().unwrap() = Some(history);
        *self.log_store.lock().unwrap() = Some(logs);
    }

    pub fn remaining_toner_pages_estimate(&self) -> i32 {
        self.state.lock().unwrap().toner_remaining_pages
    }

    pub fn shutdown(&self) {
        self.shutdown.store(true, Ordering::SeqCst);
        self.worker_notify.notify_waiters();
    }

    pub fn current_profile(&self) -> PrintProfile {
        self.state.lock().unwrap().profile.clone()
    }

    pub fn set_current_profile(&self, profile: PrintProfile) -> PrintProfile {
        let mut s = self.state.lock().unwrap();
        s.profile = profile;
        s.profile.clone()
    }

    pub fn current_health(&self) -> PrinterHealthState {
        self.state.lock().unwrap().health
    }

    pub fn status_message(&self) -> String {
        self.state.lock().unwrap().status_message.clone()
    }

    pub fn device_id(&self) -> Option<String> {
        self.state.lock().unwrap().device_id.clone()
    }

    pub fn pages_today(&self) -> i32 {
        self.state.lock().unwrap().pages_printed_today
    }

    pub fn pages_session(&self) -> i32 {
        self.state.lock().unwrap().pages_printed_session
    }

    pub fn last_poll(&self) -> DateTime<Local> {
        self.state.lock().unwrap().last_poll_at
    }

    pub fn toner_stats(&self) -> (i32, i32, i32) {
        let s = self.state.lock().unwrap();
        (s.toner_remaining_percent, s.toner_remaining_pages, s.toner_physical_pages)
    }

    pub fn is_usb_connected(&self) -> bool {
        self.transport.is_connected() && self.state.lock().unwrap().health != PrinterHealthState::Disconnected
    }

    pub fn to_ipp_printer_state(&self) -> i32 {
        match self.current_health() {
            PrinterHealthState::WarmingUp | PrinterHealthState::Printing => 4,
            PrinterHealthState::NoPaper
            | PrinterHealthState::CoverOpen
            | PrinterHealthState::PaperJam
            | PrinterHealthState::Error => 5,
            _ => 3,
        }
    }

    pub fn to_ipp_state_reasons(&self) -> &'static str {
        match self.current_health() {
            PrinterHealthState::NoPaper => "media-empty",
            PrinterHealthState::CoverOpen => "cover-open",
            PrinterHealthState::PaperJam => "media-jam",
            PrinterHealthState::Error => "other-error",
            PrinterHealthState::Disconnected => "offline",
            _ => "none",
        }
    }

    pub fn create_pending_job(
        &self,
        name: String,
        copies: i32,
        page_ranges: Option<String>,
        source_host: Option<String>,
        is_manual_duplex: bool,
        spool_id: Option<String>,
    ) -> i32 {
        let id = self.next_job_id.fetch_add(1, Ordering::SeqCst);
        let rec = PrintJobRecord {
            id,
            name,
            pages: Vec::new(),
            total_pages: 0,
            current_page: 0,
            progress_percent: 0,
            status: PrintJobStatus::Pending,
            message: "Ожидает данных...".to_string(),
            is_manual_duplex,
            copies: copies.clamp(1, 99),
            page_ranges,
            source_host,
            spool_id,
            created_at: Local::now(),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        self.state.lock().unwrap().jobs.insert(id, rec);
        id
    }

    pub fn enqueue_pages(
        &self,
        name: String,
        pages: Vec<PrintPageData>,
        manual_duplex_override: Option<bool>,
        existing_job_id: Option<i32>,
        copies: i32,
        page_ranges: Option<String>,
        source_host: Option<String>,
    ) -> PrintJobDto {
        let id = existing_job_id.unwrap_or_else(|| self.next_job_id.fetch_add(1, Ordering::SeqCst));
        let mut s = self.state.lock().unwrap();
        let is_manual_duplex = manual_duplex_override.unwrap_or(s.profile.manual_duplex) && pages.len() > 1;
        let total_pages = pages.len() as i32;
        let rec = PrintJobRecord {
            id,
            name,
            pages,
            total_pages,
            current_page: 0,
            progress_percent: 0,
            status: PrintJobStatus::Pending,
            message: "В очереди".to_string(),
            is_manual_duplex,
            copies: copies.clamp(1, 99),
            page_ranges,
            source_host,
            spool_id: None,
            created_at: Local::now(),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        let dto = rec.to_dto();
        s.jobs.insert(id, rec);
        s.pending_ids.push_back(id);
        drop(s);
        self.worker_notify.notify_one();
        dto
    }

    pub fn get_job(&self, id: i32) -> Option<PrintJobDto> {
        self.state.lock().unwrap().jobs.get(&id).map(PrintJobRecord::to_dto)
    }

    pub fn get_job_spool_id(&self, id: i32) -> Option<String> {
        self.state.lock().unwrap().jobs.get(&id).and_then(|j| j.spool_id.clone())
    }

    pub fn get_all_jobs(&self) -> Vec<PrintJobDto> {
        let s = self.state.lock().unwrap();
        let mut list: Vec<&PrintJobRecord> = s.jobs.values().collect();
        list.sort_by(|a, b| b.id.cmp(&a.id));
        list.into_iter().take(50).map(PrintJobRecord::to_dto).collect()
    }

    pub fn update_job_state(
        &self,
        id: i32,
        status: PrintJobStatus,
        message: impl Into<String>,
        progress_percent: Option<i32>,
        total_pages: Option<i32>,
        current_page: Option<i32>,
    ) -> bool {
        let mut s = self.state.lock().unwrap();
        let Some(job) = s.jobs.get_mut(&id) else {
            return false;
        };
        job.status = status;
        job.message = message.into();
        if let Some(p) = progress_percent {
            job.progress_percent = p;
        }
        if let Some(tp) = total_pages {
            job.total_pages = tp;
        }
        if let Some(cp) = current_page {
            job.current_page = cp;
        }
        true
    }

    pub fn cancel_job(&self, id: i32) -> bool {
        let mut s = self.state.lock().unwrap();
        let (was_printing, page_count) = match s.jobs.get_mut(&id) {
            Some(job) => {
                let wp = job.status == PrintJobStatus::Printing;
                let pc = job.pages.len();
                job.cancelled.store(true, Ordering::SeqCst);
                job.status = PrintJobStatus::Cancelled;
                job.message = "Отменено пользователем".to_string();
                if !wp {
                    job.pages.clear();
                }
                (wp, pc)
            }
            None => return false,
        };
        if let Some(tx) = s.duplex_tx.take() {
            let _ = tx.send(false);
        }
        if !was_printing && page_count > 0 {
            Self::trim_old_page_buffers_locked(&mut s);
        }
        true
    }

    pub fn continue_manual_duplex(&self) {
        if let Some(tx) = self.state.lock().unwrap().duplex_tx.take() {
            let _ = tx.send(true);
        }
    }

    pub fn reprint_job(&self, id: i32) -> Option<PrintJobDto> {
        let (name, pages, duplex, ranges, src) = {
            let s = self.state.lock().unwrap();
            let job = s.jobs.get(&id)?;
            if job.pages.is_empty() {
                return None;
            }
            (
                format!("{} (повтор)", job.name),
                job.pages.clone(),
                job.is_manual_duplex,
                job.page_ranges.clone(),
                job.source_host.clone(),
            )
        };
        Some(self.enqueue_pages(name, pages, Some(duplex), None, 1, ranges, src))
    }

    pub fn reprint_last_page(&self, id: i32) -> Option<PrintJobDto> {
        let (name, page, src) = {
            let s = self.state.lock().unwrap();
            let job = s.jobs.get(&id)?;
            let last = job.pages.last()?.clone();
            (format!("{} (посл. стр.)", job.name), last, job.source_host.clone())
        };
        Some(self.enqueue_pages(name, vec![page], Some(false), None, 1, None, src))
    }

    pub fn print_test_page(&self) -> PrintJobDto {
        let profile = self.current_profile();
        let mono = RasterProcessor::generate_test_page_mono(&profile.paper, &profile);
        let page = PrintPageData {
            mono_1bpp: Arc::new(mono),
            line_size_bytes: profile.paper.printable_width_bytes(),
            line_count: profile.paper.printable_height_px(),
        };
        self.enqueue_pages(
            "Тестовая страница Canon LBP2900 (Win11)".to_string(),
            vec![page],
            Some(false),
            None,
            1,
            None,
            None,
        )
    }

    pub async fn clean_fuser(&self) -> Result<(), String> {
        self.engine.clean_fuser().await
    }

    pub fn reset_toner(&self) {
        let updated = self.config_store.update(|cfg| {
            cfg.toner.equivalent_pages_used = 0.0;
            cfg.toner.physical_pages_since_reset = 0;
            cfg.toner.last_reset_at_utc = chrono::Utc::now();
        });
        let mut s = self.state.lock().unwrap();
        s.toner_remaining_percent = updated.toner.remaining_percent();
        s.toner_remaining_pages = updated.toner.remaining_pages_estimate();
        s.toner_physical_pages = updated.toner.physical_pages_since_reset;
    }

    fn record_toner_consumption(&self, pages: &[PrintPageData]) {
        if pages.is_empty() {
            return;
        }
        let mut equiv_sum = 0.0f64;
        for p in pages {
            let total_px = p.line_size_bytes * 8 * p.line_count;
            let (_, _, equiv) = RasterProcessor::calculate_toner_usage(&p.mono_1bpp, total_px);
            equiv_sum += equiv;
        }
        let count = pages.len() as i32;
        let updated = self.config_store.update(|cfg| {
            cfg.toner.equivalent_pages_used += equiv_sum;
            cfg.toner.physical_pages_since_reset += count;
        });
        let mut s = self.state.lock().unwrap();
        s.toner_remaining_percent = updated.toner.remaining_percent();
        s.toner_remaining_pages = updated.toner.remaining_pages_estimate();
        s.toner_physical_pages = updated.toner.physical_pages_since_reset;
    }

    pub fn trim_old_page_buffers_public(&self) {
        let mut s = self.state.lock().unwrap();
        Self::trim_old_page_buffers_locked(&mut s);
    }

    fn trim_old_page_buffers_locked(s: &mut QueueState) {
        let mut ids: Vec<i32> = s.jobs.keys().copied().collect();
        ids.sort_by(|a, b| b.cmp(a));
        let mut kept_latest_completed = false;
        for id in ids {
            let Some(job) = s.jobs.get_mut(&id) else {
                continue;
            };
            if matches!(
                job.status,
                PrintJobStatus::Pending | PrintJobStatus::Printing | PrintJobStatus::WaitingDuplexFlip
            ) {
                continue;
            }
            if job.status == PrintJobStatus::Completed && !kept_latest_completed {
                kept_latest_completed = true;
                if job.pages.len() <= 8 {
                    continue;
                }
            }
            if !job.pages.is_empty() {
                job.pages.clear();
                job.pages.shrink_to_fit();
            }
        }
    }

    async fn status_poll_loop(self: Arc<Self>) {
        let mut idle_no_paper_streak: u8 = 0;
        let mut idle_fault_streak: u8 = 0;
        while !self.shutdown.load(Ordering::Relaxed) {
            let cfg = self.config_store.load();
            let skip_usb = cfg.role == BridgeRole::WifiClient && cfg.client.paired_server.is_some();
            let is_printing = {
                let s = self.state.lock().unwrap();
                s.jobs.values().any(|j| j.status == PrintJobStatus::Printing)
            };

            if !skip_usb && !is_printing {
                match self.transport.try_get_device_id().await {
                    Some(dev_id) => {
                        let health_res = self.engine.query_status(true).await;
                        let mut s = self.state.lock().unwrap();
                        s.device_id = Some(dev_id);
                        match health_res {
                            Ok(st) => {
                                let (h, msg) = if st.paper_jam() {
                                    idle_fault_streak = idle_fault_streak.saturating_add(1);
                                    idle_no_paper_streak = 0;
                                    if idle_fault_streak >= 2 {
                                        (PrinterHealthState::PaperJam, "Замятие бумаги")
                                    } else {
                                        (PrinterHealthState::Ready, "Готов к печати")
                                    }
                                } else if st.cover_open() {
                                    idle_fault_streak = idle_fault_streak.saturating_add(1);
                                    idle_no_paper_streak = 0;
                                    if idle_fault_streak >= 2 {
                                        (PrinterHealthState::CoverOpen, "Открыта крышка картриджа")
                                    } else {
                                        (PrinterHealthState::Ready, "Готов к печати")
                                    }
                                } else if st.confirmed_no_paper_idle() {
                                    idle_no_paper_streak = idle_no_paper_streak.saturating_add(1);
                                    idle_fault_streak = 0;
                                    if idle_no_paper_streak >= 3 {
                                        (PrinterHealthState::NoPaper, "Нет бумаги в лотке")
                                    } else {
                                        (PrinterHealthState::Ready, "Готов к печати")
                                    }
                                } else {
                                    idle_no_paper_streak = 0;
                                    idle_fault_streak = 0;
                                    (PrinterHealthState::Ready, "Готов к печати")
                                };
                                s.health = h;
                                s.status_message = msg.to_string();
                            }
                            Err(_) => {
                                idle_no_paper_streak = 0;
                                idle_fault_streak = 0;
                                s.health = PrinterHealthState::Disconnected;
                                s.status_message = "Порт USB занят или принтер отключён".to_string();
                            }
                        }
                        s.last_poll_at = Local::now();
                    }
                    None => {
                        idle_no_paper_streak = 0;
                        idle_fault_streak = 0;
                        let mut s = self.state.lock().unwrap();
                        s.device_id = None;
                        s.health = PrinterHealthState::Disconnected;
                        s.status_message = "Принтер не подключён по USB".to_string();
                        s.last_poll_at = Local::now();
                    }
                }
            }

            let delay_ms = if is_printing { 250 } else { 3500 };
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
    }

    async fn worker_loop(self: Arc<Self>) {
        while !self.shutdown.load(Ordering::Relaxed) {
            self.worker_notify.notified().await;
            while let Some(job_id) = self.pop_next_pending() {
                let (pages, is_duplex, cancelled, profile) = {
                    let mut s = self.state.lock().unwrap();
                    let prof = s.profile.clone();
                    let Some(job) = s.jobs.get_mut(&job_id) else {
                        continue;
                    };
                    if job.status == PrintJobStatus::Cancelled || job.cancelled.load(Ordering::Relaxed) {
                        continue;
                    }
                    job.status = PrintJobStatus::Printing;
                    job.message = "Подготовка...".to_string();
                    (job.pages.clone(), job.is_manual_duplex, Arc::clone(&job.cancelled), prof)
                };

                let res = self.execute_print_job(job_id, &pages, is_duplex, &profile, &cancelled).await;
                match res {
                    Ok(()) => {
                        self.record_toner_consumption(&pages);
                        let (doc_name, src_host, total) = {
                            let mut s = self.state.lock().unwrap();
                            let today = Local::now().date_naive();
                            if s.today_date != today {
                                s.today_date = today;
                                s.pages_printed_today = 0;
                            }
                            let total = pages.len() as i32;
                            s.pages_printed_today += total;
                            s.pages_printed_session += total;
                            let mut doc_name = format!("Job #{job_id}");
                            let mut src_host = "Local".to_string();
                            if let Some(job) = s.jobs.get_mut(&job_id) {
                                doc_name = job.name.clone();
                                src_host = job.source_host.clone().unwrap_or_else(|| "Local".to_string());
                                job.progress_percent = 100;
                                job.message = "Печать завершена".to_string();
                                job.status = PrintJobStatus::Completed;
                            }
                            Self::trim_old_page_buffers_locked(&mut s);
                            (doc_name, src_host, total)
                        };
                        if let Some(hs) = self.history_store.lock().unwrap().as_ref() {
                            hs.record(HistoryRecord {
                                id: format!("job-{job_id}-{}", chrono::Utc::now().timestamp()),
                                timestamp_utc: HistoryStore::now_utc_iso(),
                                document_name: doc_name.clone(),
                                source: src_host,
                                pages: total.max(0) as u32,
                                toner_percent_delta: ((total as f64) * 0.05 * 100.0).round() / 100.0,
                                status: "Completed".to_string(),
                                error_message: None,
                            });
                        }
                        if let Some(ls) = self.log_store.lock().unwrap().as_ref() {
                            ls.info(format!("Job #{job_id} completed: {doc_name} ({total} pages)"));
                        }
                    }
                    Err(e) if cancelled.load(Ordering::Relaxed) || e.contains("отменена") || e.contains("Отменено") => {
                        let mut s = self.state.lock().unwrap();
                        if matches!(
                            s.health,
                            PrinterHealthState::NoPaper
                                | PrinterHealthState::Printing
                                | PrinterHealthState::WarmingUp
                        ) {
                            s.health = PrinterHealthState::Ready;
                            s.status_message = "Готов к печати".to_string();
                        }
                        if let Some(job) = s.jobs.get_mut(&job_id) {
                            job.status = PrintJobStatus::Cancelled;
                            job.message = "Отменено".to_string();
                            job.pages.clear();
                        }
                        Self::trim_old_page_buffers_locked(&mut s);
                        if let Some(ls) = self.log_store.lock().unwrap().as_ref() {
                            ls.warn(format!("Job #{job_id} cancelled"));
                        }
                    }
                    Err(e) => {
                        let (doc_name, src_host, total) = {
                            let mut s = self.state.lock().unwrap();
                            s.health = PrinterHealthState::Error;
                            s.status_message = e.clone();
                            let mut doc_name = format!("Job #{job_id}");
                            let mut src_host = "Local".to_string();
                            let mut total = pages.len() as u32;
                            if let Some(job) = s.jobs.get_mut(&job_id) {
                                doc_name = job.name.clone();
                                src_host = job.source_host.clone().unwrap_or_else(|| "Local".to_string());
                                total = job.total_pages.max(0) as u32;
                                job.status = PrintJobStatus::Error;
                                job.message = e.clone();
                                job.pages.clear();
                            }
                            Self::trim_old_page_buffers_locked(&mut s);
                            (doc_name, src_host, total)
                        };
                        if let Some(hs) = self.history_store.lock().unwrap().as_ref() {
                            hs.record(HistoryRecord {
                                id: format!("job-{job_id}-{}", chrono::Utc::now().timestamp()),
                                timestamp_utc: HistoryStore::now_utc_iso(),
                                document_name: doc_name.clone(),
                                source: src_host,
                                pages: total,
                                toner_percent_delta: 0.0,
                                status: "Error".to_string(),
                                error_message: Some(e.clone()),
                            });
                        }
                        if let Some(ls) = self.log_store.lock().unwrap().as_ref() {
                            ls.error(format!("Job #{job_id} failed ({doc_name}): {e}"));
                        }
                    }
                }
            }
        }
    }

    fn pop_next_pending(&self) -> Option<i32> {
        self.state.lock().unwrap().pending_ids.pop_front()
    }

    async fn execute_print_job(
        &self,
        job_id: i32,
        pages: &[PrintPageData],
        is_duplex: bool,
        profile: &PrintProfile,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<(), String> {
        let on_progress = |ev: CaptProgressEvent| {
            let mut s = self.state.lock().unwrap();
            s.health = ev.health;
            s.status_message = ev.message.clone();
            if let Some(job) = s.jobs.get_mut(&job_id) {
                job.current_page = ev.current_page;
                job.progress_percent = ev.percent;
                job.message = ev.message;
            }
        };

        if !is_duplex || pages.len() <= 1 {
            return self.engine.print_pages(pages, profile, on_progress, cancelled).await;
        }

        let odd: Vec<PrintPageData> = pages.iter().enumerate().filter(|(i, _)| i % 2 == 0).map(|(_, p)| p.clone()).collect();
        self.engine.print_pages(&odd, profile, &on_progress, cancelled).await?;

        let even: Vec<PrintPageData> = pages.iter().enumerate().filter(|(i, _)| i % 2 == 1).map(|(_, p)| p.clone()).collect();
        if even.is_empty() {
            return Ok(());
        }

        let (tx, rx) = oneshot::channel();
        {
            let mut s = self.state.lock().unwrap();
            s.duplex_tx = Some(tx);
            if let Some(job) = s.jobs.get_mut(&job_id) {
                job.status = PrintJobStatus::WaitingDuplexFlip;
                job.message = format!(
                    "Нечётные ({} стр.) напечатаны. Переверните стопку и нажмите «Продолжить чётные».",
                    odd.len()
                );
            }
        }

        let proceed = rx.await.unwrap_or(false);
        if cancelled.load(Ordering::Relaxed) || !proceed {
            return Err("Печать отменена.".to_string());
        }

        {
            let mut s = self.state.lock().unwrap();
            if let Some(job) = s.jobs.get_mut(&job_id) {
                job.status = PrintJobStatus::Printing;
            }
        }
        self.engine.print_pages(&even, profile, on_progress, cancelled).await
    }
}
