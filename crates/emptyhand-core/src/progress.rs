//! Opt-in progress communication; reminders ride existing model requests, never start their own.

use std::time::Instant;

use crate::text::PROGRESS_REMINDER;

const SILENT_RESPONSES: u32 = 5;
const SILENT_SECONDS: f64 = 60.0;
const MAX_REMINDERS: u32 = 3;

/// One user turn's silence budget. Tool output and reasoning are not user-facing progress reports.
pub struct Reminder {
    since: Instant,
    silent: u32,
    pub sent: u32,
}

impl Default for Reminder {
    fn default() -> Self {
        Self { since: Instant::now(), silent: 0, sent: 0 }
    }
}

impl Reminder {
    pub fn observe(&mut self, text: &str) {
        if !text.trim().is_empty() {
            self.since = Instant::now();
            self.silent = 0;
            self.sent = 0;
        } else {
            self.silent += 1;
        }
    }

    pub fn note(&mut self) -> Option<&'static str> {
        if self.silent == 0 || self.sent >= MAX_REMINDERS {
            return None;
        }
        if self.silent < SILENT_RESPONSES && self.since.elapsed().as_secs_f64() < SILENT_SECONDS {
            return None;
        }
        self.sent += 1;
        // Re-arm from this reminder, not from the original update, so time-based reminders cannot pile up.
        self.silent = 0;
        self.since = Instant::now();
        Some(PROGRESS_REMINDER)
    }
}
