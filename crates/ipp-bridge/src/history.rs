use chrono::{DateTime, Duration, Local, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_HISTORY_RECORDS: usize = 2000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRecord {
    pub id: String,
    pub timestamp_utc: String,
    pub document_name: String,
    pub source: String,
    pub pages: u32,
    pub toner_percent_delta: f64,
    pub status: String,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyCount {
    pub date: String,
    pub pages: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TonerForecast {
    pub avg_pages_per_day: f64,
    pub estimated_days_left: Option<u32>,
}

struct HistoryInner {
    records: Vec<HistoryRecord>,
}

pub struct HistoryStore {
    file_path: PathBuf,
    inner: Mutex<HistoryInner>,
}

impl HistoryStore {
    pub fn new(file_path: PathBuf) -> Arc<Self> {
        if let Some(parent) = file_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let records = load_records(&file_path);
        Arc::new(Self {
            file_path,
            inner: Mutex::new(HistoryInner { records }),
        })
    }

    pub fn record(&self, rec: HistoryRecord) {
        let mut guard = self.inner.lock().unwrap();
        let line = serde_json::to_string(&rec).ok();
        guard.records.push(rec);
        if guard.records.len() > MAX_HISTORY_RECORDS {
            let excess = guard.records.len() - MAX_HISTORY_RECORDS;
            guard.records.drain(0..excess);
            rewrite_records(&self.file_path, &guard.records);
        } else if let Some(json_line) = line {
            if let Ok(mut f) = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.file_path)
            {
                let _ = writeln!(f, "{json_line}");
            }
        }
    }

    pub fn list(&self, limit: usize) -> Vec<HistoryRecord> {
        let guard = self.inner.lock().unwrap();
        let n = limit.min(guard.records.len());
        guard.records.iter().rev().take(n).cloned().collect()
    }

    pub fn daily_counts_30d(&self) -> Vec<(String, u32)> {
        let guard = self.inner.lock().unwrap();
        let today = Local::now().date_naive();
        let mut by_date: HashMap<String, u32> = HashMap::new();
        for rec in &guard.records {
            if rec.status != "Completed" {
                continue;
            }
            if let Ok(dt) = DateTime::parse_from_rfc3339(&rec.timestamp_utc) {
                let d = dt.with_timezone(&Local).date_naive();
                let key = d.format("%Y-%m-%d").to_string();
                *by_date.entry(key).or_insert(0) += rec.pages;
            }
        }
        let mut out = Vec::with_capacity(30);
        for offset in (0..30).rev() {
            let day = today - Duration::days(offset);
            let key = day.format("%Y-%m-%d").to_string();
            let label = day.format("%d.%m").to_string();
            let count = by_date.get(&key).copied().unwrap_or(0);
            out.push((label, count));
        }
        out
    }

    pub fn toner_forecast(&self, remaining_pages: u32) -> TonerForecast {
        let counts = self.daily_counts_30d();
        let total: u32 = counts.iter().map(|(_, c)| *c).sum();
        let avg = (total as f64) / 30.0;
        let days_left = if avg >= 0.05 {
            Some(((remaining_pages as f64) / avg).round().max(0.0) as u32)
        } else {
            None
        };
        TonerForecast {
            avg_pages_per_day: (avg * 100.0).round() / 100.0,
            estimated_days_left: days_left,
        }
    }

    pub fn now_utc_iso() -> String {
        Utc::now().to_rfc3339()
    }
}

fn load_records(path: &Path) -> Vec<HistoryRecord> {
    let Ok(file) = fs::File::open(path) else {
        return Vec::new();
    };
    let reader = BufReader::new(file);
    let mut out = Vec::new();
    for line in reader.lines().map_while(Result::ok) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(rec) = serde_json::from_str::<HistoryRecord>(trimmed) {
            out.push(rec);
        }
    }
    if out.len() > MAX_HISTORY_RECORDS {
        let excess = out.len() - MAX_HISTORY_RECORDS;
        out.drain(0..excess);
    }
    out
}

fn rewrite_records(path: &Path, records: &[HistoryRecord]) {
    let tmp = path.with_extension("jsonl.tmp");
    if let Ok(mut f) = fs::File::create(&tmp) {
        for rec in records {
            if let Ok(line) = serde_json::to_string(rec) {
                let _ = writeln!(f, "{line}");
            }
        }
        let _ = f.flush();
        drop(f);
        let _ = fs::rename(&tmp, path);
    }
}
