use chrono::Local;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_MEMORY_LOGS: usize = 500;
const DEFAULT_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const DEFAULT_MAX_FILES: usize = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub timestamp: String,
    pub level: String,
    pub message: String,
}

pub struct RotatingLogStore {
    log_path: PathBuf,
    max_file_bytes: u64,
    max_files: usize,
    entries: Mutex<VecDeque<LogEntry>>,
}

impl RotatingLogStore {
    pub fn new(log_dir: PathBuf) -> Arc<Self> {
        Self::with_limits(log_dir, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_FILES)
    }

    pub fn with_limits(log_dir: PathBuf, max_file_bytes: u64, max_files: usize) -> Arc<Self> {
        let _ = fs::create_dir_all(&log_dir);
        let log_path = log_dir.join("canon-lbp2900.log");
        Arc::new(Self {
            log_path,
            max_file_bytes: max_file_bytes.max(1024),
            max_files: max_files.max(2),
            entries: Mutex::new(VecDeque::with_capacity(MAX_MEMORY_LOGS)),
        })
    }

    pub fn info(&self, message: impl Into<String>) {
        self.write("INFO", message.into());
    }

    pub fn warn(&self, message: impl Into<String>) {
        self.write("WARN", message.into());
    }

    pub fn error(&self, message: impl Into<String>) {
        self.write("ERROR", message.into());
    }

    pub fn write(&self, level: &str, message: String) {
        let now = Local::now();
        let entry = LogEntry {
            timestamp: now.format("%H:%M:%S%.3f").to_string(),
            level: level.to_ascii_uppercase(),
            message,
        };
        let line = format!(
            "{} [{}] {}\n",
            now.format("%Y-%m-%d %H:%M:%S%.3f"),
            entry.level,
            entry.message
        );

        let mut guard = self.entries.lock().unwrap();
        if guard.len() >= MAX_MEMORY_LOGS {
            guard.pop_front();
        }
        guard.push_back(entry);

        if let Ok(meta) = fs::metadata(&self.log_path) {
            if meta.len().saturating_add(line.len() as u64) > self.max_file_bytes {
                rotate_files(&self.log_path, self.max_files);
            }
        }
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
        {
            let _ = f.write_all(line.as_bytes());
        }
    }

    pub fn recent(&self, limit: usize) -> Vec<LogEntry> {
        let guard = self.entries.lock().unwrap();
        let n = limit.min(guard.len());
        guard.iter().rev().take(n).cloned().collect()
    }

    pub fn log_path(&self) -> &Path {
        &self.log_path
    }
}

fn rotate_files(base: &Path, max_files: usize) {
    let base_str = base.to_string_lossy();
    let oldest = PathBuf::from(format!("{base_str}.{}", max_files - 1));
    let _ = fs::remove_file(oldest);
    for idx in (1..(max_files - 1)).rev() {
        let src = PathBuf::from(format!("{base_str}.{idx}"));
        let dst = PathBuf::from(format!("{base_str}.{}", idx + 1));
        if src.exists() {
            let _ = fs::rename(src, dst);
        }
    }
    if base.exists() {
        let first = PathBuf::from(format!("{base_str}.1"));
        let _ = fs::rename(base, first);
    }
}
