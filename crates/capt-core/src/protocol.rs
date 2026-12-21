use crate::config::PrintProfile;
use crate::hiscoa::{HiScoaEncoder, HiScoaEobType, HiScoaParams};
use async_trait::async_trait;
use chrono::{Datelike, Local, Timelike};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub mod capt_cmd {
    pub const NOP: u16 = 41120;
    pub const CHK_JOB_STAT: u16 = 41121;
    pub const CHK_X_STATUS: u16 = 41128;
    pub const IEEE_IDENT: u16 = 41376;
    pub const IDENT: u16 = 41377;
    pub const JOB_BEGIN: u16 = 41632;
    pub const START0: u16 = 41890;
    pub const PRINT_DATA: u16 = 49312;
    pub const PRINT_DATA_END: u16 = 49316;
    pub const SET_PARM_PAGE: u16 = 53408;
    pub const SET_PARM_1: u16 = 53409;
    pub const SET_PARM_2: u16 = 53410;
    pub const SET_PARM_HISCOA: u16 = 53412;
    pub const SET_PARMS: u16 = 53417;
    pub const CHK_STATUS: u16 = 57504;
    pub const START2: u16 = 57506;
    pub const START1: u16 = 57507;
    pub const START3: u16 = 57508;
    pub const UPLOAD2: u16 = 57509;
    pub const FIRE: u16 = 57511;
    pub const JOB_END: u16 = 57513;
    pub const CLEAN_FUSER: u16 = 57519;
    pub const JOB_SETUP: u16 = 57761;
    pub const GPIO: u16 = 57762;
}

#[derive(Debug, Clone)]
pub struct PrintPageData {
    pub mono_1bpp: Arc<Vec<u8>>,
    pub line_size_bytes: i32,
    pub line_count: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrinterHealthState {
    Disconnected,
    Ready,
    WarmingUp,
    Printing,
    NoPaper,
    CoverOpen,
    PaperJam,
    Error,
}

impl fmt::Display for PrinterHealthState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Disconnected => "Disconnected",
            Self::Ready => "Ready",
            Self::WarmingUp => "WarmingUp",
            Self::Printing => "Printing",
            Self::NoPaper => "NoPaper",
            Self::CoverOpen => "CoverOpen",
            Self::PaperJam => "PaperJam",
            Self::Error => "Error",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone)]
pub struct CaptProgressEvent {
    pub health: PrinterHealthState,
    pub current_page: i32,
    pub total_pages: i32,
    pub message: String,
    pub percent: i32,
}

#[derive(Debug, Clone, Default)]
pub struct CaptStatus {
    pub words: [u16; 7],
    pub page_decoding: u16,
    pub page_printing: u16,
    pub page_out: u16,
    pub page_completed: u16,
    pub page_received: u16,
}

impl CaptStatus {
    pub fn ready1(&self) -> bool { (self.words[0] & 0x8000) != 0 }
    pub fn ready2(&self) -> bool { (self.words[0] & 0x1000) != 0 }
    pub fn job_stat_changed(&self) -> bool { (self.words[0] & 0x0200) != 0 }
    pub fn x_status_changed(&self) -> bool { (self.words[0] & 0x0100) != 0 }
    pub fn busy(&self) -> bool { (self.words[0] & 0x0080) != 0 }
    pub fn uninit1(&self) -> bool { (self.words[0] & 0x0020) != 0 }
    pub fn uninit2(&self) -> bool { (self.words[0] & 0x0010) != 0 }
    pub fn buffer_full(&self) -> bool { (self.words[0] & 0x0004) != 0 }
    pub fn no_paper1(&self) -> bool { (self.words[0] & 0x0002) != 0 }
    pub fn processing(&self) -> bool { (self.words[0] & 0x0001) != 0 }
    pub fn no_paper2(&self) -> bool { (self.words[1] & 0x4000) != 0 }
    pub fn processing1(&self) -> bool { (self.words[1] & 0x0080) != 0 }
    pub fn button(&self) -> bool { (self.words[1] & 0x0020) != 0 }
    pub fn printing(&self) -> bool { (self.words[1] & 0x0004) != 0 }
    pub fn power_up(&self) -> bool { (self.words[1] & 0x0001) != 0 }
    pub fn not_error(&self) -> bool { (self.words[2] & 0x0080) != 0 }
    pub fn cover_open(&self) -> bool { (self.words[2] & 0x0002) != 0 }
    pub fn paper_jam(&self) -> bool { (self.words[2] & 0x0008) != 0 }
    pub fn no_paper(&self) -> bool { self.no_paper1() || self.no_paper2() }

    pub fn is_actively_working(&self) -> bool {
        self.printing()
            || self.processing()
            || self.processing1()
            || self.busy()
            || self.power_up()
            || self.uninit1()
            || self.uninit2()
    }

    pub fn confirmed_no_paper_during_print(&self) -> bool {
        !self.cover_open()
            && !self.paper_jam()
            && !self.is_actively_working()
            && (self.no_paper2() || (self.no_paper1() && !self.ready1() && !self.ready2()))
    }

    pub fn confirmed_no_paper_idle(&self) -> bool {
        !self.cover_open()
            && !self.paper_jam()
            && !self.is_actively_working()
            && self.no_paper1()
            && self.no_paper2()
            && !self.ready1()
            && !self.ready2()
    }

    pub fn to_health_state(&self) -> PrinterHealthState {
        if self.paper_jam() {
            PrinterHealthState::PaperJam
        } else if self.cover_open() {
            PrinterHealthState::CoverOpen
        } else if self.power_up() || self.uninit1() || self.uninit2() {
            PrinterHealthState::WarmingUp
        } else if self.printing() || self.processing() || self.processing1() || self.busy() {
            PrinterHealthState::Printing
        } else if self.confirmed_no_paper_during_print() {
            PrinterHealthState::NoPaper
        } else {
            PrinterHealthState::Ready
        }
    }

    pub fn parse_payload(s: &[u8]) -> Self {
        let mut st = Self::default();
        let le16 = |off: usize| -> u16 { u16::from_le_bytes([s[off], s[off + 1]]) };
        if s.len() >= 2 { st.words[0] = le16(0); }
        if s.len() >= 10 { st.words[1] = le16(8); }
        if s.len() >= 22 {
            st.words[2] = le16(10);
            st.words[3] = le16(12);
            st.page_decoding = le16(14);
            st.page_printing = le16(16);
            st.page_out = le16(18);
            st.page_completed = le16(20);
        }
        if s.len() >= 26 { st.words[4] = le16(24); }
        if s.len() >= 32 { st.words[5] = le16(30); }
        if s.len() >= 36 { st.page_received = le16(34); }
        if s.len() >= 40 { st.words[6] = le16(38); }
        st
    }
}

#[async_trait]
pub trait PrinterTransport: Send + Sync {
    fn is_connected(&self) -> bool;
    async fn try_get_device_id(&self) -> Option<String>;
    async fn write_bytes(&self, data: &[u8]) -> Result<(), String>;
    async fn read_bytes(&self, max_bytes: usize) -> Result<Vec<u8>, String>;
}

const MAGIC_BUF0: [u8; 8] = [0, 0, 30, 0, 0, 0, 0, 0];
const MAGIC_BUF2: [u8; 16] = [238, 219, 234, 173, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
const GPIO_INIT: [u8; 16] = [49, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

pub struct Lbp2900Engine {
    transport: Arc<dyn PrinterTransport>,
    io_lock: tokio::sync::Mutex<()>,
    job_id: Mutex<u16>,
    pub poll_interval_ms: u64,
}

impl Lbp2900Engine {
    pub fn new(transport: Arc<dyn PrinterTransport>) -> Self {
        Self {
            transport,
            io_lock: tokio::sync::Mutex::new(()),
            job_id: Mutex::new(1),
            poll_interval_ms: 250,
        }
    }

    pub fn build_packet(cmd: u16, payload: &[u8]) -> Vec<u8> {
        let len = 4 + payload.len();
        let mut out = vec![0u8; len];
        out[0..2].copy_from_slice(&cmd.to_le_bytes());
        out[2..4].copy_from_slice(&(len as u16).to_le_bytes());
        out[4..].copy_from_slice(payload);
        out
    }

    pub fn build_multi_packet(outer_cmd: u16, inner: &[(u16, Option<&[u8]>)]) -> Vec<u8> {
        let inner_len: usize = inner
            .iter()
            .map(|(_, p)| 4 + p.map_or(0, |s| s.len()))
            .sum();
        let total_len = 4 + inner_len;
        let mut out = vec![0u8; total_len];
        out[0..2].copy_from_slice(&outer_cmd.to_le_bytes());
        out[2..4].copy_from_slice(&(total_len as u16).to_le_bytes());
        let mut pos = 4;
        for &(cmd, payload) in inner {
            let plen = payload.map_or(0, |s| s.len());
            let sub_len = 4 + plen;
            out[pos..pos + 2].copy_from_slice(&cmd.to_le_bytes());
            out[pos + 2..pos + 4].copy_from_slice(&(sub_len as u16).to_le_bytes());
            if let Some(p) = payload {
                out[pos + 4..pos + 4 + plen].copy_from_slice(p);
            }
            pos += sub_len;
        }
        out
    }

    async fn send_recv(&self, cmd: u16, payload: &[u8]) -> Result<Vec<u8>, String> {
        let pkt = Self::build_packet(cmd, payload);
        self.transport.write_bytes(&pkt).await?;
        let mut buf: Vec<u8> = Vec::with_capacity(128);
        let mut stale = 0;
        loop {
            let chunk = self.transport.read_bytes(4096).await?;
            if chunk.is_empty() {
                return Err(format!("CAPT timeout waiting reply for 0x{cmd:04X}"));
            }
            buf.extend_from_slice(&chunk);
            if buf.len() < 6 {
                continue;
            }
            let rcmd = u16::from_le_bytes([buf[0], buf[1]]);
            if rcmd != cmd {
                if stale >= 4 {
                    return Err(format!("CAPT unexpected reply 0x{rcmd:04X} for 0x{cmd:04X}"));
                }
                stale += 1;
                buf.clear();
                continue;
            }
            let rlen = u16::from_le_bytes([buf[2], buf[3]]) as usize;
            let bcd_len = ((buf[2] >> 4) as usize) * 10
                + ((buf[2] & 0xF) as usize)
                + (((buf[3] >> 4) as usize) * 10 + ((buf[3] & 0xF) as usize)) * 100;
            if buf.len() >= rlen || buf.len() == bcd_len {
                return Ok(buf[4..].to_vec());
            }
        }
    }

    pub async fn query_status(&self, extended: bool) -> Result<CaptStatus, String> {
        let _io = self.io_lock.lock().await;
        let p = self.send_recv(capt_cmd::CHK_STATUS, &[]).await?;
        let mut st = CaptStatus::parse_payload(&p);
        if extended || st.x_status_changed() {
            let xp = self.send_recv(capt_cmd::CHK_X_STATUS, &[]).await?;
            st = CaptStatus::parse_payload(&xp);
        }
        Ok(st)
    }

    async fn get_x_status(&self) -> Result<CaptStatus, String> {
        let _ = self.send_recv(capt_cmd::CHK_STATUS, &[]).await?;
        let xp = self.send_recv(capt_cmd::CHK_X_STATUS, &[]).await?;
        Ok(CaptStatus::parse_payload(&xp))
    }

    async fn wait_ready(&self, stage: &str) -> Result<(), String> {
        let max_polls = 120usize.max(30_000 / self.poll_interval_ms.max(20) as usize);
        let mut last_st = CaptStatus::default();
        for _ in 0..max_polls {
            last_st = self.get_x_status().await?;
            if !last_st.busy() {
                return Ok(());
            }
            sleep_ms(self.poll_interval_ms).await;
        }
        Err(format!(
            "Таймаут ожидания готовности принтера Canon LBP2900 (Busy) на этапе {stage} [w0=0x{:04X}, w1=0x{:04X}, w2=0x{:04X}].",
            last_st.words[0], last_st.words[1], last_st.words[2]
        ))
    }

    async fn send_job_setup(&self, fg: u8, page: u16) -> Result<(), String> {
        let now = Local::now();
        let jid = *self.job_id.lock().unwrap();
        let mut a = [0u8; 72];
        a[4] = (page & 0xFF) as u8;
        a[5] = ((page >> 8) & 0xFF) as u8;
        a[16] = fg;
        a[17] = 1;
        a[18] = (jid & 0xFF) as u8;
        a[19] = ((jid >> 8) & 0xFF) as u8;
        a[20] = 196;
        a[21] = 255;
        a[22] = 136;
        a[23] = 255;
        let yr = (now.year() - 1900) as u16;
        a[24] = (yr & 0xFF) as u8;
        a[25] = ((yr >> 8) & 0xFF) as u8;
        a[26] = (now.month0()) as u8;
        a[27] = now.day() as u8;
        a[28] = now.hour() as u8;
        a[29] = now.minute() as u8;
        a[30] = now.second() as u8;
        a[31] = 1;
        self.send_recv(capt_cmd::JOB_SETUP, &a).await?;
        Ok(())
    }

    pub async fn clean_fuser(&self) -> Result<(), String> {
        let _io = self.io_lock.lock().await;
        self.send_recv(capt_cmd::IDENT, &[]).await?;
        self.send_recv(capt_cmd::CLEAN_FUSER, &[]).await?;
        Ok(())
    }

    pub async fn print_pages<F>(
        &self,
        pages: &[PrintPageData],
        profile: &PrintProfile,
        mut progress: F,
        cancelled: &std::sync::atomic::AtomicBool,
    ) -> Result<(), String>
    where
        F: FnMut(CaptProgressEvent) + Send,
    {
        if pages.is_empty() {
            return Ok(());
        }
        let _io = self.io_lock.lock().await;
        let check_cancel = || -> Result<(), String> {
            if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                Err("Отменено".to_string())
            } else {
                Ok(())
            }
        };

        let max_comp_size = pages
            .iter()
            .map(|p| (p.line_size_bytes as usize) * 70 * 2 + 128)
            .max()
            .unwrap_or(256)
            .max(256);
        let mut comp_buf = vec![0u8; max_comp_size];
        let mut packet_buf = vec![0u8; 65284];

        progress(CaptProgressEvent {
            health: PrinterHealthState::WarmingUp,
            current_page: 0,
            total_pages: pages.len() as i32,
            message: "Инициализация Canon LBP2900...".to_string(),
            percent: 0,
        });
        self.send_recv(capt_cmd::IDENT, &[]).await?;
        sleep_ms(self.poll_interval_ms.min(300)).await;
        self.get_x_status().await?;
        self.send_recv(capt_cmd::START0, &[]).await?;
        let jb = self.send_recv(capt_cmd::JOB_BEGIN, &MAGIC_BUF0).await?;
        let jid = if jb.len() < 4 {
            1
        } else {
            u16::from_le_bytes([jb[2], jb[3]])
        };
        *self.job_id.lock().unwrap() = jid;
        self.send_recv(capt_cmd::GPIO, &GPIO_INIT).await?;
        self.wait_ready("after_gpio").await?;
        self.send_job_setup(1, 0).await?;
        self.wait_ready("after_job_setup_1").await?;

        for (page_idx, page) in pages.iter().enumerate() {
            check_cancel()?;
            let page_num = (page_idx + 1) as i32;
            let total_pages = pages.len() as i32;
            progress(CaptProgressEvent {
                health: PrinterHealthState::Printing,
                current_page: page_num,
                total_pages,
                message: format!("Подготовка страницы {page_num} из {total_pages}..."),
                percent: ((page_idx * 100) / pages.len()) as i32,
            });
            let mut capt_st = self.get_x_status().await?;
            if capt_st.uninit1() || capt_st.uninit2() || capt_st.no_paper() {
                self.send_recv(capt_cmd::START1, &[]).await?;
                self.send_recv(capt_cmd::START2, &[]).await?;
                self.send_recv(capt_cmd::START3, &[]).await?;
                self.wait_ready("after_start123").await?;
                self.send_recv(capt_cmd::UPLOAD2, &MAGIC_BUF2).await?;
                self.wait_ready("after_upload2").await?;
            }
            let max_buf_polls = 120usize.max(30_000 / self.poll_interval_ms.max(20) as usize);
            let mut bp = 0usize;
            while self.get_x_status().await?.buffer_full() {
                check_cancel()?;
                if bp >= max_buf_polls {
                    return Err("Таймаут ожидания освобождения буфера принтера Canon LBP2900.".to_string());
                }
                sleep_ms(self.poll_interval_ms).await;
                bp += 1;
            }
            let page_parms = Self::build_page_parms(page, profile);
            let hiscoa_parms = HiScoaParams::default().to_packet_bytes();
            let multi = Self::build_multi_packet(
                capt_cmd::SET_PARMS,
                &[
                    (capt_cmd::SET_PARM_PAGE, Some(&page_parms)),
                    (capt_cmd::SET_PARM_HISCOA, Some(&hiscoa_parms)),
                    (capt_cmd::SET_PARM_1, None),
                    (capt_cmd::SET_PARM_2, None),
                ],
            );
            self.transport.write_bytes(&multi).await?;

            let total_lines = page.line_count as usize;
            let line_bytes = page.line_size_bytes as usize;
            let mut band_counter = 0usize;
            let mut line_pos = 0usize;
            while line_pos < total_lines {
                check_cancel()?;
                let n = (total_lines - line_pos).min(70);
                let eob = if line_pos + n >= total_lines {
                    HiScoaEobType::Last
                } else {
                    HiScoaEobType::Normal
                };
                let band_slice = &page.mono_1bpp[line_pos * line_bytes..line_pos * line_bytes + n * line_bytes];
                let comp_len = HiScoaEncoder::compress_band(
                    &mut comp_buf,
                    band_slice,
                    line_bytes,
                    n,
                    eob,
                    None,
                )?;
                let pct = ((page_idx * 100 + ((line_pos + n) * 80) / total_lines.max(1)) / pages.len()) as i32;
                if band_counter % 4 == 0 {
                    progress(CaptProgressEvent {
                        health: PrinterHealthState::Printing,
                        current_page: page_num,
                        total_pages,
                        message: format!("Передача страницы {page_num} из {total_pages}..."),
                        percent: pct.clamp(1, 99),
                    });
                }
                let mut offset = 0usize;
                while offset < comp_len {
                    let chunk = (comp_len - offset).min(65280);
                    band_counter += 1;
                    if band_counter % 16 == 0 {
                        self.wait_ready("during_band_stream").await?;
                    }
                    let pkt_len = 4 + chunk;
                    packet_buf[0..2].copy_from_slice(&capt_cmd::PRINT_DATA.to_le_bytes());
                    packet_buf[2..4].copy_from_slice(&(pkt_len as u16).to_le_bytes());
                    packet_buf[4..pkt_len].copy_from_slice(&comp_buf[offset..offset + chunk]);
                    self.transport.write_bytes(&packet_buf[..pkt_len]).await?;
                    offset += chunk;
                }
                line_pos += n;
            }
            let eod = Self::build_packet(capt_cmd::PRINT_DATA_END, &[]);
            self.transport.write_bytes(&eod).await?;

            loop {
                check_cancel()?;
                sleep_ms(self.poll_interval_ms).await;
                capt_st = self.get_x_status().await?;
                if capt_st.page_received == capt_st.page_decoding {
                    break;
                }
            }
            let decoding_page = capt_st.page_decoding;
            self.send_job_setup(2, decoding_page).await?;
            self.wait_ready("before_fire").await?;
            let fire_arg = decoding_page.to_le_bytes();
            self.send_recv(capt_cmd::FIRE, &fire_arg).await?;
            self.wait_ready("after_fire").await?;
            self.send_job_setup(6, decoding_page).await?;

            let mut no_paper_polls = 0usize;
            let mut reported_no_paper = false;
            loop {
                check_cancel()?;
                capt_st = self.get_x_status().await?;
                if capt_st.page_out == decoding_page {
                    break;
                }
                if capt_st.cover_open() {
                    no_paper_polls = 0;
                    reported_no_paper = false;
                    progress(CaptProgressEvent {
                        health: PrinterHealthState::CoverOpen,
                        current_page: page_num,
                        total_pages,
                        message: "Открыта крышка картриджа.".to_string(),
                        percent: 0,
                    });
                } else if capt_st.confirmed_no_paper_during_print() {
                    no_paper_polls += 1;
                    if no_paper_polls >= 16 {
                        reported_no_paper = true;
                        progress(CaptProgressEvent {
                            health: PrinterHealthState::NoPaper,
                            current_page: page_num,
                            total_pages,
                            message: "Нет бумаги! Вложите лист A4 в лоток.".to_string(),
                            percent: 0,
                        });
                    }
                    if no_paper_polls >= 24 && no_paper_polls % 20 == 0 {
                        self.send_recv(capt_cmd::START1, &[]).await?;
                        self.send_recv(capt_cmd::START2, &[]).await?;
                        self.send_recv(capt_cmd::START3, &[]).await?;
                        self.wait_ready("nopaper_retry_start").await?;
                        self.send_recv(capt_cmd::FIRE, &fire_arg).await?;
                        self.wait_ready("nopaper_retry_fire").await?;
                    }
                } else {
                    if reported_no_paper {
                        reported_no_paper = false;
                        progress(CaptProgressEvent {
                            health: PrinterHealthState::Printing,
                            current_page: page_num,
                            total_pages,
                            message: format!("Печать страницы {page_num} из {total_pages}..."),
                            percent: ((page_idx * 100 + 80) / pages.len()).clamp(1, 99) as i32,
                        });
                    }
                    no_paper_polls = 0;
                }
                sleep_ms(self.poll_interval_ms).await;
            }
        }

        let st2 = loop {
            check_cancel()?;
            let s = self.get_x_status().await?;
            if s.page_completed == s.page_decoding {
                break s;
            }
            sleep_ms(self.poll_interval_ms).await;
        };
        self.send_job_setup(4, st2.page_completed).await?;
        let jid = *self.job_id.lock().unwrap();
        self.send_recv(capt_cmd::JOB_END, &jid.to_le_bytes()).await?;
        progress(CaptProgressEvent {
            health: PrinterHealthState::Ready,
            current_page: pages.len() as i32,
            total_pages: pages.len() as i32,
            message: "Печать завершена.".to_string(),
            percent: 100,
        });
        Ok(())
    }

    pub fn build_page_parms(page: &PrintPageData, profile: &PrintProfile) -> [u8; 40] {
        let paper = &profile.paper;
        let toner_save_byte: u8 = if profile.toner_save { 1 } else { 0 };
        let density_byte: u8 = (profile.toner_density & 0x1F) << 2;
        let mut obj = [
            0, 0, 48, 42, paper.capt_size_code, 0, 0, 0, density_byte, 28,
            28, 28, profile.media_type, 17, 4, 0, 1, 1, 2, toner_save_byte,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 1, 0, 0, 0,
        ];
        obj[22..24].copy_from_slice(&(paper.margin_top_px as u16).to_le_bytes());
        obj[24..26].copy_from_slice(&(paper.margin_left_px as u16).to_le_bytes());
        obj[26..28].copy_from_slice(&(page.line_size_bytes as u16).to_le_bytes());
        obj[28..30].copy_from_slice(&(page.line_count as u16).to_le_bytes());
        obj[30..32].copy_from_slice(&(paper.width_px as u16).to_le_bytes());
        obj[32..34].copy_from_slice(&(paper.height_px as u16).to_le_bytes());
        obj
    }
}

async fn sleep_ms(ms: u64) {
    if ms == 0 {
        return;
    }
    tokio::time::sleep(Duration::from_millis(ms)).await;
}
