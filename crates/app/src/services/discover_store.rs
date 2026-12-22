//! `DiscoverStore`: Discover's durable state (ADR 20261025-54 §8, S-A). One
//! append-only event log per device per month in the Drive appDataFolder,
//! `discover-<device>-<yyyy-MM>.jsonl`. A device only ever writes its own
//! files, so the tablet and the laptop cannot overwrite each other's decisions.
//! Unsaved events also wait in localStorage, so a missing scope, a dropped
//! connection or a closed tab loses nothing.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

use tgd_core::discover::state::{DiscoverEvent, DiscoverState, parse_log, serialize_log};
use tgd_core::time::DateTimeOffset;

use crate::browser;
use crate::notify;
use crate::services::app_data::{self, AppDataError};
use crate::services::auth;

pub const FILE_PREFIX: &str = "discover-";
const DEVICE_KEY: &str = "discover:device:v1";
const PENDING_KEY: &str = "discover:pending:v1";
const FLUSH_DELAY: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveStatus {
    Loading,
    Saved,
    Saving,
    Pending,
    NeedsConsent,
    Failed,
}

impl SaveStatus {
    /// The C# enum's name, as `data-save-status` shows it.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Loading => "Loading",
            Self::Saved => "Saved",
            Self::Saving => "Saving",
            Self::Pending => "Pending",
            Self::NeedsConsent => "NeedsConsent",
            Self::Failed => "Failed",
        }
    }
}

struct Store {
    /// This device, current month: the file's whole content.
    own: Vec<DiscoverEvent>,
    /// Not yet in Drive.
    pending: Vec<DiscoverEvent>,
    file_ids: HashMap<String, String>,
    device: String,
    seq: i64,
    state: DiscoverState,
    status: SaveStatus,
    detail: Option<String>,
    /// Bumped by every `schedule_flush`, so only the last delay flushes.
    flush_generation: u64,
    flushing: bool,
    flush_again: bool,
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store {
        own: Vec::new(),
        pending: Vec::new(),
        file_ids: HashMap::new(),
        device: String::new(),
        seq: 0,
        state: DiscoverState::default(),
        status: SaveStatus::Loading,
        detail: None,
        flush_generation: 0,
        flushing: false,
        flush_again: false,
    });
}

/// A short borrow: never call JS or another service inside `f`.
fn with<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    crate::platform::check_ui_thread("discover_store");
    STORE.with(|s| f(&mut s.borrow_mut()))
}

/// Reads the fold. Keep `f` short and free of calls back into services.
pub fn with_state<R>(f: impl FnOnce(&DiscoverState) -> R) -> R {
    crate::platform::check_ui_thread("discover_store");
    STORE.with(|s| f(&s.borrow().state))
}

#[must_use]
pub fn status() -> SaveStatus {
    with(|s| s.status)
}

#[must_use]
pub fn status_detail() -> Option<String> {
    with(|s| s.detail.clone())
}

/// `DateTimeOffset.UtcNow`.
#[must_use]
pub fn now() -> DateTimeOffset {
    DateTimeOffset::parse(&crate::platform::iso_now()).unwrap_or_else(DateTimeOffset::unix_epoch)
}

fn month_file(device: &str, at: DateTimeOffset) -> String {
    format!("{FILE_PREFIX}{device}-{}.jsonl", at.0.format("%Y-%m"))
}

fn new_device_id() -> String {
    (0..10)
        .map(|_| {
            let n = (crate::platform::random() * 16.0) as u32 % 16;
            char::from_digit(n, 16).unwrap_or('0')
        })
        .collect()
}

fn save_pending(pending: &[DiscoverEvent]) {
    if let Ok(json) = serde_json::to_string(pending) {
        browser::local_set(PENDING_KEY, &json);
    }
}

fn changed() {
    notify::discover_changed();
}

fn fail(e: &AppDataError) -> (SaveStatus, Option<String>) {
    match e {
        AppDataError::Scope(m) => (SaveStatus::NeedsConsent, Some(m.clone())),
        other => (SaveStatus::Failed, Some(other.to_string())),
    }
}

pub async fn load() {
    let mut device = browser::local_get(DEVICE_KEY).unwrap_or_default();
    if device.is_empty() {
        device = new_device_id();
        browser::local_set(DEVICE_KEY, &device);
    }
    let mut pending: Vec<DiscoverEvent> = browser::local_get(PENDING_KEY)
        .filter(|j| !j.is_empty())
        // A corrupt queue is dropped, not fatal.
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default();

    let mut all: Vec<DiscoverEvent> = Vec::new();
    let mut own: Vec<DiscoverEvent> = Vec::new();
    let mut file_ids: HashMap<String, String> = HashMap::new();
    let current_file = month_file(&device, now());
    let read: Result<(), AppDataError> = async {
        let token = auth::get_token()
            .await
            .filter(|t| !t.is_empty())
            .ok_or_else(|| AppDataError::Auth("No access token".to_owned()))?;
        for file in app_data::list(FILE_PREFIX, &token).await? {
            file_ids.insert(file.name.clone(), file.id.clone());
            let events = parse_log(&app_data::read(&file.id, &token).await?);
            if file.name == current_file {
                own.extend(events.iter().cloned());
            }
            all.extend(events);
        }
        Ok(())
    }
    .await;
    let (status, detail) = match &read {
        Ok(()) if pending.is_empty() => (SaveStatus::Saved, None),
        Ok(()) => (SaveStatus::Pending, None),
        Err(e) => fail(e),
    };

    let own_seqs: HashSet<i64> = all
        .iter()
        .filter(|e| e.device == device)
        .map(|e| e.seq)
        .collect();
    let seq = all
        .iter()
        .chain(pending.iter())
        .filter(|e| e.device == device)
        .map(|e| e.seq)
        .max()
        .unwrap_or(0);
    // Pending events already in Drive (saved, but the tab closed before the
    // queue was cleared) are not doubled.
    pending.retain(|e| !(e.device == device && own_seqs.contains(&e.seq)));
    all.extend(pending.iter().cloned());
    let state = DiscoverState::fold(&all);
    let flush = !pending.is_empty() && status == SaveStatus::Pending;
    with(|s| {
        s.device = device;
        s.own.extend(own);
        s.file_ids.extend(file_ids);
        s.pending = pending;
        s.seq = seq;
        s.state = state;
        s.status = status;
        s.detail = detail;
    });
    changed();
    if flush {
        schedule_flush();
    }
}

/// Records one event: applied at once, saved shortly after.
pub fn append(mut e: DiscoverEvent) {
    let pending = with(|s| {
        e.at = now();
        e.device = s.device.clone();
        s.seq += 1;
        e.seq = s.seq;
        s.state.apply(&e);
        s.pending.push(e);
        if s.status != SaveStatus::NeedsConsent {
            s.status = SaveStatus::Pending;
        }
        s.pending.clone()
    });
    save_pending(&pending);
    changed();
    if status() != SaveStatus::NeedsConsent {
        schedule_flush();
    }
}

pub fn schedule_flush() {
    let generation = with(|s| {
        s.flush_generation += 1;
        s.flush_generation
    });
    crate::platform::spawn(async move {
        browser::sleep(FLUSH_DELAY).await;
        if with(|s| s.flush_generation) == generation {
            flush().await;
        }
    });
}

/// Writes pending events to this device's current-month file. One flush at a
/// time: a call during a flush runs once more after it.
pub async fn flush() {
    let busy = with(|s| {
        if s.flushing {
            s.flush_again = true;
            true
        } else {
            s.flushing = true;
            false
        }
    });
    if busy {
        return;
    }
    loop {
        flush_once().await;
        let again = with(|s| {
            let again = s.flush_again;
            s.flush_again = false;
            if !again {
                s.flushing = false;
            }
            again
        });
        if !again {
            break;
        }
    }
}

async fn flush_once() {
    let Some((batch, device, own)) = with(|s| {
        if s.pending.is_empty() {
            return None;
        }
        s.status = SaveStatus::Saving;
        Some((s.pending.clone(), s.device.clone(), s.own.clone()))
    }) else {
        return;
    };
    changed();

    let result: Result<(), AppDataError> = async {
        let token = auth::get_token()
            .await
            .filter(|t| !t.is_empty())
            .ok_or_else(|| AppDataError::Auth("No access token".to_owned()))?;
        let current = month_file(&device, now());
        let mut groups: Vec<(String, Vec<DiscoverEvent>)> = Vec::new();
        for e in &batch {
            let name = month_file(&device, e.at);
            match groups.iter_mut().find(|(n, _)| *n == name) {
                Some((_, g)) => g.push(e.clone()),
                None => groups.push((name, vec![e.clone()])),
            }
        }
        let mut own = own;
        for (name, group) in groups {
            let is_current = name == current;
            // The current month's file is rewritten whole; Drive cannot append.
            let content = if is_current {
                let mut lines = own.clone();
                lines.extend(group.iter().cloned());
                serialize_log(&lines)
            } else {
                serialize_log(&group)
            };
            let id = with(|s| s.file_ids.get(&name).cloned());
            match id {
                Some(id) => app_data::update(&id, &content, &token).await?,
                None => {
                    let id = app_data::create(&name, &content, &token).await?;
                    with(|s| s.file_ids.insert(name.clone(), id));
                }
            }
            if is_current {
                own.extend(group.iter().cloned());
                with(|s| s.own.extend(group));
            }
        }
        Ok(())
    }
    .await;

    let pending = with(|s| {
        match &result {
            Ok(()) => {
                s.pending
                    .retain(|e| !batch.iter().any(|b| b.device == e.device && b.seq == e.seq));
                s.status = if s.pending.is_empty() {
                    SaveStatus::Saved
                } else {
                    SaveStatus::Pending
                };
                s.detail = None;
            }
            Err(e) => {
                let (status, detail) = fail(e);
                s.status = status;
                s.detail = detail;
            }
        }
        s.pending.clone()
    });
    if result.is_ok() {
        save_pending(&pending);
    }
    changed();
}

/// After Toni granted the scope: read Drive again and save what waited.
pub async fn retry() {
    with(|s| {
        s.own.clear();
        s.file_ids.clear();
    });
    load().await;
    if matches!(status(), SaveStatus::Pending | SaveStatus::Saved) {
        flush().await;
    }
}
