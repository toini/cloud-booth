//! `AppErrors`: collects notices so they reach the screen, not just the console.

use std::cell::RefCell;

use crate::browser;
use crate::notify;

const MAX_RETAINED: usize = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Info,
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppError {
    pub summary: String,
    pub detail: Option<String>,
    pub at_ms: f64,
    pub severity: Severity,
}

impl AppError {
    /// "HH:mm:ss", local.
    #[must_use]
    pub fn time(&self) -> String {
        browser::local_time(self.at_ms)
    }
}

thread_local! {
    static ENTRIES: RefCell<Vec<AppError>> = const { RefCell::new(Vec::new()) };
}

fn add(summary: &str, detail: Option<String>, severity: Severity) {
    let level = match severity {
        Severity::Info => "info",
        Severity::Error => "error",
    };
    // A log line, not console.error: what the .NET client wrote to stdout.
    browser::log(&match &detail {
        Some(d) => format!("[{level}] {summary} :: {d}"),
        None => format!("[{level}] {summary}"),
    });
    crate::platform::check_ui_thread("errors");
    ENTRIES.with(|e| {
        let mut e = e.borrow_mut();
        e.insert(
            0,
            AppError {
                summary: summary.to_owned(),
                detail,
                at_ms: browser::epoch_ms(),
                severity,
            },
        );
        e.truncate(MAX_RETAINED);
    });
    notify::errors_changed();
}

/// An error, with an optional detail line.
pub fn report(summary: &str, detail: Option<String>) {
    add(summary, detail, Severity::Error);
}

/// A notice: shown, but the banner stays in its info colours.
pub fn info(summary: &str, detail: Option<String>) {
    add(summary, detail, Severity::Info);
}

pub fn clear() {
    crate::platform::check_ui_thread("errors");
    let had = ENTRIES.with(|e| {
        let mut e = e.borrow_mut();
        let had = !e.is_empty();
        e.clear();
        had
    });
    if had {
        notify::errors_changed();
    }
}

#[must_use]
pub fn entries() -> Vec<AppError> {
    crate::platform::check_ui_thread("errors");
    ENTRIES.with(|e| e.borrow().clone())
}
