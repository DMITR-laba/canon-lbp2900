use crate::protocol::PrintPageData;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BridgeRole {
    #[default]
    LocalUsb,
    WifiServer,
    WifiClient,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum PrintPreset {
    #[default]
    Document = 0,
    Photo = 1,
    TonerSave = 2,
    Blueprint = 3,
}

impl PrintPreset {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Photo,
            2 => Self::TonerSave,
            3 => Self::Blueprint,
            _ => Self::Document,
        }
    }

    pub fn from_str_or_num(s: &str) -> Option<Self> {
        if let Ok(n) = s.trim().parse::<u8>() {
            return Some(Self::from_u8(n));
        }
        match s.trim().to_ascii_lowercase().as_str() {
            "document" => Some(Self::Document),
            "photo" => Some(Self::Photo),
            "tonersave" | "toner_save" => Some(Self::TonerSave),
            "blueprint" => Some(Self::Blueprint),
            _ => None,
        }
    }

    pub fn as_name(self) -> &'static str {
        match self {
            Self::Document => "Document",
            Self::Photo => "Photo",
            Self::TonerSave => "TonerSave",
            Self::Blueprint => "Blueprint",
        }
    }
}

impl Serialize for PrintPreset {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for PrintPreset {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = PrintPreset;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("PrintPreset int or string")
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(PrintPreset::from_u8(v as u8))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(PrintPreset::from_u8(v.max(0) as u8))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(PrintPreset::from_str_or_num(v).unwrap_or_default())
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum DitheringMode {
    #[default]
    Threshold = 0,
    FloydSteinberg = 1,
    Atkinson = 2,
    Bayer4x4 = 3,
}

impl DitheringMode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::FloydSteinberg,
            2 => Self::Atkinson,
            3 => Self::Bayer4x4,
            _ => Self::Threshold,
        }
    }

    pub fn from_str_or_num(s: &str) -> Option<Self> {
        if let Ok(n) = s.trim().parse::<u8>() {
            return Some(Self::from_u8(n));
        }
        match s.trim().to_ascii_lowercase().as_str() {
            "threshold" => Some(Self::Threshold),
            "floydsteinberg" | "floyd_steinberg" => Some(Self::FloydSteinberg),
            "atkinson" => Some(Self::Atkinson),
            "bayer4x4" | "bayer_4x4" => Some(Self::Bayer4x4),
            _ => None,
        }
    }
}

impl Serialize for DitheringMode {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u8(*self as u8)
    }
}

impl<'de> Deserialize<'de> for DitheringMode {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> serde::de::Visitor<'de> for V {
            type Value = DitheringMode;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("DitheringMode int or string")
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(DitheringMode::from_u8(v as u8))
            }
            fn visit_i64<E: serde::de::Error>(self, v: i64) -> Result<Self::Value, E> {
                Ok(DitheringMode::from_u8(v.max(0) as u8))
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(DitheringMode::from_str_or_num(v).unwrap_or_default())
            }
        }
        d.deserialize_any(V)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaperFormat {
    pub name: String,
    pub ipp_media_name: String,
    pub capt_size_code: u8,
    pub width_px: i32,
    pub height_px: i32,
    pub margin_left_px: i32,
    pub margin_top_px: i32,
    #[serde(default = "default_printable_width_bytes")]
    pub printable_width_bytes: i32,
    #[serde(default = "default_printable_width_px")]
    pub printable_width_px: i32,
    #[serde(default = "default_printable_height_px")]
    pub printable_height_px: i32,
}

fn default_printable_width_bytes() -> i32 {
    588
}
fn default_printable_width_px() -> i32 {
    4704
}
fn default_printable_height_px() -> i32 {
    6780
}

impl Default for PaperFormat {
    fn default() -> Self {
        Self::a4()
    }
}

impl PaperFormat {
    pub fn new(
        name: &str,
        ipp_media_name: &str,
        capt_size_code: u8,
        width_px: i32,
        height_px: i32,
        margin_left_px: i32,
        margin_top_px: i32,
    ) -> Self {
        let pwb = ((width_px - margin_left_px * 2) / 8) & !3;
        Self {
            name: name.to_string(),
            ipp_media_name: ipp_media_name.to_string(),
            capt_size_code,
            width_px,
            height_px,
            margin_left_px,
            margin_top_px,
            printable_width_bytes: pwb,
            printable_width_px: pwb * 8,
            printable_height_px: height_px - margin_top_px * 2,
        }
    }

    pub fn recompute_derived(&mut self) {
        self.printable_width_bytes = ((self.width_px - self.margin_left_px * 2) / 8) & !3;
        self.printable_width_px = self.printable_width_bytes * 8;
        self.printable_height_px = self.height_px - self.margin_top_px * 2;
    }

    pub fn printable_width_bytes(&self) -> i32 {
        ((self.width_px - self.margin_left_px * 2) / 8) & !3
    }

    pub fn printable_width_px(&self) -> i32 {
        self.printable_width_bytes() * 8
    }

    pub fn printable_height_px(&self) -> i32 {
        self.height_px - self.margin_top_px * 2
    }

    pub fn a4() -> Self {
        Self::new("A4", "iso_a4_210x297mm", 2, 4960, 7016, 118, 118)
    }

    pub fn a5() -> Self {
        Self::new("A5", "iso_a5_148x210mm", 3, 3496, 4960, 118, 118)
    }

    pub fn letter() -> Self {
        Self::new("Letter", "na_letter_8.5x11in", 13, 5100, 6600, 118, 118)
    }

    pub fn legal() -> Self {
        Self::new("Legal", "na_legal_8.5x14in", 12, 5100, 8400, 118, 118)
    }

    pub fn b5() -> Self {
        Self::new("B5", "jis_b5_182x257mm", 7, 4299, 6071, 118, 118)
    }

    pub fn from_ipp_media(media: Option<&str>) -> Self {
        let Some(m) = media else {
            return Self::a4();
        };
        let low = m.trim().to_ascii_lowercase();
        if low.is_empty() {
            return Self::a4();
        }
        if low.contains("letter") {
            Self::letter()
        } else if low.contains("a5") {
            Self::a5()
        } else if low.contains("legal") {
            Self::legal()
        } else if low.contains("b5") {
            Self::b5()
        } else {
            Self::a4()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintProfile {
    #[serde(default)]
    pub preset: PrintPreset,
    #[serde(default = "default_dithering")]
    pub dithering: DitheringMode,
    #[serde(default)]
    pub toner_save: bool,
    #[serde(default)]
    pub manual_duplex: bool,
    #[serde(default = "default_toner_density")]
    pub toner_density: u8,
    #[serde(default = "default_threshold")]
    pub threshold: i32,
    #[serde(default)]
    pub media_type: u8,
    #[serde(default)]
    pub paper: PaperFormat,
    #[serde(default = "default_n_up")]
    pub n_up: i32,
    #[serde(default = "default_true")]
    pub fit_to_page: bool,
    #[serde(default)]
    pub orientation: i32,
}

fn default_dithering() -> DitheringMode {
    DitheringMode::FloydSteinberg
}
fn default_toner_density() -> u8 {
    15
}
fn default_threshold() -> i32 {
    128
}
fn default_n_up() -> i32 {
    1
}
fn default_true() -> bool {
    true
}

impl Default for PrintProfile {
    fn default() -> Self {
        Self::from_preset(PrintPreset::Document)
    }
}

impl PrintProfile {
    pub fn from_preset(preset: PrintPreset) -> Self {
        match preset {
            PrintPreset::Document => Self {
                preset: PrintPreset::Document,
                dithering: DitheringMode::Threshold,
                toner_save: false,
                manual_duplex: false,
                toner_density: 15,
                threshold: 135,
                media_type: 0,
                paper: PaperFormat::a4(),
                n_up: 1,
                fit_to_page: true,
                orientation: 0,
            },
            PrintPreset::Photo => Self {
                preset: PrintPreset::Photo,
                dithering: DitheringMode::FloydSteinberg,
                toner_save: false,
                manual_duplex: false,
                toner_density: 18,
                threshold: 128,
                media_type: 0,
                paper: PaperFormat::a4(),
                n_up: 1,
                fit_to_page: true,
                orientation: 0,
            },
            PrintPreset::TonerSave => Self {
                preset: PrintPreset::TonerSave,
                dithering: DitheringMode::Bayer4x4,
                toner_save: true,
                manual_duplex: false,
                toner_density: 8,
                threshold: 150,
                media_type: 0,
                paper: PaperFormat::a4(),
                n_up: 1,
                fit_to_page: true,
                orientation: 0,
            },
            PrintPreset::Blueprint => Self {
                preset: PrintPreset::Blueprint,
                dithering: DitheringMode::Threshold,
                toner_save: false,
                manual_duplex: false,
                toner_density: 24,
                threshold: 175,
                media_type: 0,
                paper: PaperFormat::a4(),
                n_up: 1,
                fit_to_page: true,
                orientation: 0,
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedClientRecord {
    #[serde(default)]
    pub client_id: String,
    #[serde(default)]
    pub client_name: String,
    #[serde(default)]
    pub token_hash: String,
    #[serde(default = "Utc::now")]
    pub paired_at_utc: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerWifiConfig {
    #[serde(default = "default_instance_id")]
    pub instance_id: String,
    #[serde(default = "default_machine_name")]
    pub display_name: String,
    #[serde(default)]
    pub primary_mac: String,
    #[serde(default)]
    pub all_macs: Vec<String>,
    #[serde(default)]
    pub paired_clients: Vec<PairedClientRecord>,
    #[serde(default)]
    pub active_pin: Option<String>,
    #[serde(default)]
    pub active_pin_expires_at_utc: Option<DateTime<Utc>>,
    #[serde(default)]
    pub public_url: String,
}

fn default_instance_id() -> String {
    Uuid::new_v4().to_string()
}

pub fn machine_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "WindowsPC".to_string())
}

fn default_machine_name() -> String {
    machine_name()
}

impl Default for ServerWifiConfig {
    fn default() -> Self {
        Self {
            instance_id: default_instance_id(),
            display_name: default_machine_name(),
            primary_mac: String::new(),
            all_macs: Vec::new(),
            paired_clients: Vec::new(),
            active_pin: None,
            active_pin_expires_at_utc: None,
            public_url: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairedServerConfig {
    #[serde(default)]
    pub instance_id: String,
    #[serde(default)]
    pub host_name: String,
    #[serde(default)]
    pub last_known_ip: String,
    #[serde(default)]
    pub remote_url: String,
    #[serde(default)]
    pub tailscale_address: String,
    #[serde(default = "default_listen_port")]
    pub port: u16,
    #[serde(default)]
    pub mac_address: String,
    #[serde(default)]
    pub alternate_macs: Vec<String>,
    #[serde(default)]
    pub broadcast_address: String,
    #[serde(default)]
    pub auth_token: String,
    #[serde(default = "Utc::now")]
    pub paired_at_utc: DateTime<Utc>,
}

fn default_listen_port() -> u16 {
    16310
}
fn default_discovery_port() -> u16 {
    16311
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WolSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_wake_wait")]
    pub wake_wait_seconds: i32,
    #[serde(default = "default_burst_count")]
    pub packet_burst_count: i32,
}

fn default_wake_wait() -> i32 {
    15
}
fn default_burst_count() -> i32 {
    3
}

impl Default for WolSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            wake_wait_seconds: 15,
            packet_burst_count: 3,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfflineSpoolSettings {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_max_buffered")]
    pub max_buffered_jobs: usize,
    #[serde(default = "default_retry_ms")]
    pub retry_interval_ms: u64,
}

fn default_max_buffered() -> usize {
    20
}
fn default_retry_ms() -> u64 {
    4000
}

impl Default for OfflineSpoolSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_buffered_jobs: 20,
            retry_interval_ms: 4000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ClientWifiConfig {
    #[serde(default)]
    pub paired_server: Option<PairedServerConfig>,
    #[serde(default)]
    pub last_entered_ip: String,
    #[serde(default)]
    pub wol: WolSettings,
    #[serde(default)]
    pub offline_spool: OfflineSpoolSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TonerCartridgeState {
    #[serde(default = "default_toner_cap")]
    pub capacity_equivalent_pages: i32,
    #[serde(default)]
    pub equivalent_pages_used: f64,
    #[serde(default)]
    pub physical_pages_since_reset: i32,
    #[serde(default = "Utc::now")]
    pub last_reset_at_utc: DateTime<Utc>,
}

fn default_toner_cap() -> i32 {
    2000
}

impl Default for TonerCartridgeState {
    fn default() -> Self {
        Self {
            capacity_equivalent_pages: 2000,
            equivalent_pages_used: 0.0,
            physical_pages_since_reset: 0,
            last_reset_at_utc: Utc::now(),
        }
    }
}

impl TonerCartridgeState {
    pub fn remaining_pages_estimate(&self) -> i32 {
        let cap = self.capacity_equivalent_pages.max(100) as f64;
        (cap - self.equivalent_pages_used).round().max(0.0) as i32
    }

    pub fn remaining_percent(&self) -> i32 {
        let cap = self.capacity_equivalent_pages.max(100) as f64;
        (((cap - self.equivalent_pages_used) * 100.0 / cap)
            .clamp(0.0, 100.0)
            .round()) as i32
    }
}

pub const DEFAULT_GITHUB_REPO: &str = "DMITR-laba/canon-lbp2900";

fn default_github_repo() -> String {
    DEFAULT_GITHUB_REPO.to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateConfig {
    #[serde(default = "default_github_repo")]
    pub github_repo: String,
    #[serde(default = "default_update_channel")]
    pub channel: String,
    #[serde(default = "default_true")]
    pub auto_check: bool,
}

fn default_update_channel() -> String {
    "stable".to_string()
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            github_repo: default_github_repo(),
            channel: default_update_channel(),
            auto_check: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowStateConfig {
    #[serde(default)]
    pub x: Option<f32>,
    #[serde(default)]
    pub y: Option<f32>,
    #[serde(default = "default_window_width")]
    pub width: f32,
    #[serde(default = "default_window_height")]
    pub height: f32,
    #[serde(default)]
    pub maximized: bool,
}

fn default_window_width() -> f32 {
    1240.0
}

fn default_window_height() -> f32 {
    820.0
}

impl Default for WindowStateConfig {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            width: default_window_width(),
            height: default_window_height(),
            maximized: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiPreferencesConfig {
    #[serde(default = "default_ui_theme")]
    pub theme: String,
    #[serde(default = "default_true")]
    pub toast_enabled: bool,
    #[serde(default = "default_true")]
    pub taskbar_progress: bool,
}

fn default_ui_theme() -> String {
    "dark".to_string()
}

impl Default for UiPreferencesConfig {
    fn default() -> Self {
        Self {
            theme: default_ui_theme(),
            toast_enabled: true,
            taskbar_progress: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: i32,
    #[serde(default)]
    pub role: BridgeRole,
    #[serde(default = "default_listen_port")]
    pub listen_port: u16,
    #[serde(default = "default_discovery_port")]
    pub discovery_port: u16,
    #[serde(default)]
    pub server: ServerWifiConfig,
    #[serde(default)]
    pub client: ClientWifiConfig,
    #[serde(default)]
    pub toner: TonerCartridgeState,
    #[serde(default)]
    pub update: UpdateConfig,
    #[serde(default)]
    pub window: WindowStateConfig,
    #[serde(default)]
    pub ui: UiPreferencesConfig,
}

fn default_schema_version() -> i32 {
    1
}

impl Default for BridgeConfig {
    fn default() -> Self {
        Self {
            schema_version: 1,
            role: BridgeRole::LocalUsb,
            listen_port: 16310,
            discovery_port: 16311,
            server: ServerWifiConfig::default(),
            client: ClientWifiConfig::default(),
            toner: TonerCartridgeState::default(),
            update: UpdateConfig::default(),
            window: WindowStateConfig::default(),
            ui: UiPreferencesConfig::default(),
        }
    }
}

pub struct BridgeConfigStore {
    config_path: PathBuf,
    sync: Mutex<()>,
}

impl BridgeConfigStore {
    pub fn new(custom_path: Option<&Path>) -> Self {
        let config_path = if let Some(p) = custom_path {
            p.to_path_buf()
        } else {
            default_data_dir().join("bridge-config.json")
        };
        Self {
            config_path,
            sync: Mutex::new(()),
        }
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn load(&self) -> BridgeConfig {
        let _g = self.sync.lock().unwrap();
        self.load_unlocked()
    }

    pub fn save(&self, cfg: &BridgeConfig) {
        let _g = self.sync.lock().unwrap();
        let mut copy = cfg.clone();
        Self::normalize(&mut copy);
        self.save_unlocked(&copy);
    }

    pub fn update<F>(&self, mutator: F) -> BridgeConfig
    where
        F: FnOnce(&mut BridgeConfig),
    {
        let _g = self.sync.lock().unwrap();
        let mut cfg = self.load_unlocked();
        mutator(&mut cfg);
        Self::normalize(&mut cfg);
        self.save_unlocked(&cfg);
        cfg
    }

    fn load_unlocked(&self) -> BridgeConfig {
        if !self.config_path.exists() {
            let mut cfg = BridgeConfig::default();
            Self::normalize(&mut cfg);
            self.save_unlocked(&cfg);
            return cfg;
        }
        match fs::read_to_string(&self.config_path) {
            Ok(txt) => match serde_json::from_str::<BridgeConfig>(&txt) {
                Ok(mut cfg) => {
                    Self::normalize(&mut cfg);
                    cfg
                }
                Err(_) => {
                    let mut cfg = BridgeConfig::default();
                    Self::normalize(&mut cfg);
                    self.save_unlocked(&cfg);
                    cfg
                }
            },
            Err(_) => {
                let mut cfg = BridgeConfig::default();
                Self::normalize(&mut cfg);
                cfg
            }
        }
    }

    fn save_unlocked(&self, cfg: &BridgeConfig) {
        if let Some(dir) = self.config_path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let tmp = self.config_path.with_extension("json.tmp");
        if let Ok(json) = serde_json::to_string_pretty(cfg) {
            if fs::write(&tmp, json).is_ok() {
                let _ = fs::rename(&tmp, &self.config_path);
            }
        }
    }

    fn normalize(cfg: &mut BridgeConfig) {
        if cfg.listen_port == 0 {
            cfg.listen_port = 16310;
        }
        if cfg.discovery_port == 0 {
            cfg.discovery_port = 16311;
        }
        if cfg.server.instance_id.trim().is_empty() {
            cfg.server.instance_id = Uuid::new_v4().to_string();
        }
        if cfg.server.display_name.trim().is_empty() {
            cfg.server.display_name = machine_name();
        }
        if cfg.toner.capacity_equivalent_pages < 100 {
            cfg.toner.capacity_equivalent_pages = 2000;
        }
    }
}

pub fn default_data_dir() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        PathBuf::from(local).join("CanonLbp2900")
    } else {
        std::env::temp_dir().join("CanonLbp2900")
    }
}

pub struct PageRangeHelper;

impl PageRangeHelper {
    pub fn try_parse(expr: Option<&str>) -> Result<Vec<(i32, i32)>, String> {
        let Some(raw) = expr else {
            return Ok(Vec::new());
        };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }
        let mut ranges = Vec::new();
        for part in trimmed.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            if let Some((a, b)) = part.split_once('-') {
                if b.contains('-') {
                    return Err(format!("Некорректный диапазон страниц: '{part}'."));
                }
                let start: i32 = a
                    .trim()
                    .parse()
                    .map_err(|_| format!("Некорректный диапазон страниц: '{part}'."))?;
                let end: i32 = b
                    .trim()
                    .parse()
                    .map_err(|_| format!("Некорректный диапазон страниц: '{part}'."))?;
                if start < 1 || end < start {
                    return Err(format!("Некорректный диапазон страниц: '{part}'."));
                }
                ranges.push((start, end));
            } else {
                let p: i32 = part
                    .parse()
                    .map_err(|_| format!("Некорректный номер страницы: '{part}'."))?;
                if p < 1 {
                    return Err(format!("Некорректный номер страницы: '{part}'."));
                }
                ranges.push((p, p));
            }
        }
        Ok(ranges)
    }

    pub fn resolve_zero_based_indices(ranges: &[(i32, i32)], total_pages: usize) -> Vec<usize> {
        if total_pages == 0 {
            return Vec::new();
        }
        if ranges.is_empty() {
            return (0..total_pages).collect();
        }
        let mut set = BTreeSet::new();
        for &(start, end) in ranges {
            if start >= 1 && end >= start {
                let s = (start as usize).max(1);
                let e = (end as usize).min(total_pages);
                for p in s..=e {
                    set.insert(p - 1);
                }
            }
        }
        set.into_iter().collect()
    }

    pub fn filter_pages(pages: Vec<PrintPageData>, ranges: &[(i32, i32)]) -> Vec<PrintPageData> {
        if pages.is_empty() || ranges.is_empty() {
            return pages;
        }
        let idx = Self::resolve_zero_based_indices(ranges, pages.len());
        idx.into_iter().map(|i| pages[i].clone()).collect()
    }

    pub fn expand_copies(pages: Vec<PrintPageData>, copies: i32) -> Vec<PrintPageData> {
        let copies = copies.clamp(1, 99) as usize;
        if copies <= 1 || pages.is_empty() {
            return pages;
        }
        let mut out = Vec::with_capacity(pages.len() * copies);
        for _ in 0..copies {
            out.extend(pages.iter().cloned());
        }
        out
    }
}
