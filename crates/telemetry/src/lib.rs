// SPDX-License-Identifier: GPL-3.0-or-later
//! Privacy-preserving local diagnostic logging and health bundle export.
//!
//! Strictly local-only: never phones home, never collects personal data, and never
//! inspects DJ music libraries or local audio files (Section 13).

use b2b_session_protocol::json::{JsonObjectBuilder, JsonValue};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticEntry {
    pub timestamp_unix_ms: u64,
    pub level: LogLevel,
    pub component: String,
    pub message: String,
}

/// Thread-safe bounded ring buffer of local diagnostic events for the UI and opt-in export.
#[derive(Clone)]
pub struct DiagnosticLog {
    inner: Arc<Mutex<VecDeque<DiagnosticEntry>>>,
    max_entries: usize,
}

impl DiagnosticLog {
    pub fn new(max_entries: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(VecDeque::with_capacity(max_entries.min(4096)))),
            max_entries: max_entries.max(32),
        }
    }

    pub fn record(&self, level: LogLevel, component: &str, message: impl Into<String>) {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        if let Ok(mut guard) = self.inner.lock() {
            if guard.len() >= self.max_entries {
                guard.pop_front();
            }
            guard.push_back(DiagnosticEntry {
                timestamp_unix_ms: ts,
                level,
                component: component.to_string(),
                message: message.into(),
            });
        }
    }

    pub fn info(&self, component: &str, msg: impl Into<String>) {
        self.record(LogLevel::Info, component, msg);
    }

    pub fn warn(&self, component: &str, msg: impl Into<String>) {
        self.record(LogLevel::Warn, component, msg);
    }

    pub fn error(&self, component: &str, msg: impl Into<String>) {
        self.record(LogLevel::Error, component, msg);
    }

    pub fn recent(&self, limit: usize) -> Vec<DiagnosticEntry> {
        let Ok(guard) = self.inner.lock() else {
            return Vec::new();
        };
        let skip = guard.len().saturating_sub(limit);
        guard.iter().skip(skip).cloned().collect()
    }

    pub fn export_json(&self) -> String {
        let items: Vec<JsonValue> = self
            .recent(self.max_entries)
            .into_iter()
            .map(|e| {
                JsonObjectBuilder::new()
                    .u64("ts_ms", e.timestamp_unix_ms)
                    .str("level", e.level.as_str())
                    .str("component", e.component)
                    .str("message", e.message)
                    .build()
            })
            .collect();
        JsonObjectBuilder::new()
            .str("privacy_notice", "Local diagnostics only; zero music library or PII data included.")
            .value("events", JsonValue::Array(items))
            .build()
            .to_json_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_diagnostic_log_exports_clean_json() {
        let log = DiagnosticLog::new(32);
        log.info("audio", "Opus encoder initialized at 48 kHz stereo");
        log.warn("network", "Packet loss spiked to 4.2%; stepping bitrate down");
        assert_eq!(log.recent(10).len(), 2);
        let json = log.export_json();
        assert!(json.contains("zero music library"));
        assert!(json.contains("Opus encoder initialized"));
    }
}
