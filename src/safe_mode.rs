//! Safe mode: cinder stops changing anything and only relays Discord's
//! traffic, so that Discord keeps working even when a mod breaks.
//!
//! It turns on by itself when:
//! - mods crash (a Rust panic, caught) three times within ten minutes, or
//! - Discord cannot use what cinder sends: three times within five minutes,
//!   the gateway connection closes less than 30 seconds after loading, or
//!   Discord closes it because it could not read what it got.
//!
//! It can also be turned on by hand ("Pause all mods"). It stays on until the
//! mods are turned back on (tray menu, settings page), and across restarts,
//! but not across versions: a new cinder may have fixed the problem.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::state::App;

const FILE: &str = "safe-mode.json";
const CRASHES: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_secs(10 * 60);
const FAILED_LOADS: usize = 3;
const FAILED_LOAD_WINDOW: Duration = Duration::from_secs(5 * 60);
/// A gateway connection closed sooner than this after READY: Discord did not load.
pub const SHORT_SESSION: Duration = Duration::from_secs(30);

/// Why and since when the mods are paused (saved in `safe-mode.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub reason: String,
    /// Seconds since 1970.
    pub since: u64,
    /// cinder version that turned it on.
    pub version: String,
    /// Turned on by the user, not by a problem.
    pub manual: bool,
}

pub struct SafeMode {
    active: AtomicBool,
    record: Mutex<Option<Record>>,
    file: Option<PathBuf>,
    crashes: Mutex<VecDeque<Instant>>,
    failed_loads: Mutex<VecDeque<Instant>>,
    /// Mod crashes since cinder started (bug reports).
    crashes_seen: AtomicU64,
    /// Bumped at each change, so that the tray menu can follow.
    pub changes: AtomicU64,
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default()
}

/// Adds an event to `times`, forgets the ones older than `window`, and says
/// whether `limit` events happened within it.
fn count(times: &Mutex<VecDeque<Instant>>, now: Instant, window: Duration, limit: usize) -> bool {
    let mut times = times.lock().unwrap_or_else(|e| e.into_inner());
    times.push_back(now);
    while times.front().is_some_and(|t| now.duration_since(*t) > window) {
        times.pop_front();
    }
    times.len() >= limit
}

impl SafeMode {
    /// Off, with nothing saved (tests).
    pub fn off() -> Self {
        Self {
            active: AtomicBool::new(false),
            record: Mutex::new(None),
            file: None,
            crashes: Mutex::new(VecDeque::new()),
            failed_loads: Mutex::new(VecDeque::new()),
            crashes_seen: AtomicU64::new(0),
            changes: AtomicU64::new(0),
        }
    }

    /// As it was left by this version of cinder in `root`.
    pub fn load(root: &Path) -> Self {
        let file = root.join(FILE);
        let record = std::fs::read_to_string(&file).ok().and_then(|text| serde_json::from_str::<Record>(&text).ok());
        let record = match record {
            Some(r) if r.version == env!("CARGO_PKG_VERSION") => {
                warn!("safe mode is on since an earlier start: {}", r.reason);
                Some(r)
            }
            Some(r) => {
                info!("safe mode turned off: cinder was updated since ({})", r.reason);
                let _ = std::fs::remove_file(&file);
                None
            }
            None => None,
        };
        Self { active: AtomicBool::new(record.is_some()), record: Mutex::new(record), file: Some(file), ..Self::off() }
    }

    /// How many times mods crashed since cinder started.
    pub fn crashes_seen(&self) -> u64 {
        self.crashes_seen.load(Ordering::Relaxed)
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn status(&self) -> Option<Record> {
        self.record.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn changed(&self) {
        self.changes.fetch_add(1, Ordering::Relaxed);
    }

    /// Pauses every mod. `manual`: the user asked, no notification.
    pub fn enter(&self, app: &App, reason: &str, manual: bool) {
        if self.active.swap(true, Ordering::Relaxed) {
            return;
        }
        let record =
            Record { reason: reason.to_string(), since: now_secs(), version: env!("CARGO_PKG_VERSION").into(), manual };
        if let Some(file) = &self.file {
            if let Ok(text) = serde_json::to_string_pretty(&record) {
                let _ = std::fs::write(file, text);
            }
        }
        *self.record.lock().unwrap_or_else(|e| e.into_inner()) = Some(record);
        self.changed();
        if manual {
            info!("safe mode on (asked by the user)");
        } else {
            warn!("safe mode on: {reason}");
            app.notify(
                "cinder paused its mods",
                &format!(
                    "{reason} Discord now works without cinder's changes. Turn the mods back on from the cinder icon \
                     when you want to try again."
                ),
            );
        }
    }

    /// Turns the mods back on.
    pub fn leave(&self) {
        if !self.active.swap(false, Ordering::Relaxed) {
            return;
        }
        *self.record.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.crashes.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.failed_loads.lock().unwrap_or_else(|e| e.into_inner()).clear();
        if let Some(file) = &self.file {
            let _ = std::fs::remove_file(file);
        }
        self.changed();
        info!("safe mode off: mods are back on");
    }

    /// A mod crashed (its panic was caught).
    pub fn mod_crashed(&self, app: &App, what: &str) {
        self.crashes_seen.fetch_add(1, Ordering::Relaxed);
        app.health.problem(what, true);
        warn!("a mod crashed ({what}): the original data was used instead");
        if count(&self.crashes, Instant::now(), CRASH_WINDOW, CRASHES) {
            self.enter(app, "Some mods crashed several times.", false);
        }
    }

    /// Discord did not load: the connection closed right after READY, or
    /// Discord refused what it got.
    pub fn failed_load(&self, app: &App, what: &str) {
        warn!("Discord may not have loaded: {what}");
        if count(&self.failed_loads, Instant::now(), FAILED_LOAD_WINDOW, FAILED_LOADS) {
            self.enter(app, "Discord had trouble loading several times in a row.", false);
        }
    }

    /// A gateway connection that had loaded (READY) is closed.
    pub fn session_ended(&self, app: &App, lasted: Duration) {
        if lasted < SHORT_SESSION {
            self.failed_load(app, &format!("the gateway connection closed {}s after loading", lasted.as_secs()));
        } else {
            self.failed_loads.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }
}

/// Runs mod code, catching a crash. `None` if it crashed: the caller then
/// uses the original data, and the crash counts toward safe mode.
pub fn guard<T>(app: &App, what: &str, f: impl FnOnce() -> T) -> Option<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(value) => Some(value),
        Err(_) => {
            // A lock held by the crashed code would make every later use fail.
            app.clear_poison();
            app.safe.mod_crashed(app, what);
            None
        }
    }
}

/// Gateway close codes meaning that Discord could not read what it got.
pub fn is_refusal(code: u16) -> bool {
    matches!(code, 4001 | 4002)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_crashes_pause_the_mods() {
        let app = App::for_tests();
        assert!(!app.safe.is_active());
        for _ in 0..2 {
            assert!(guard(&app, "test", || panic!("boom")).is_none());
        }
        assert!(!app.safe.is_active());
        assert_eq!(guard(&app, "test", || 7), Some(7));
        assert!(guard(&app, "test", || panic!("boom")).is_none());
        assert!(app.safe.is_active());
        let record = app.safe.status().unwrap();
        assert!(!record.manual);
        app.safe.leave();
        assert!(!app.safe.is_active());
        assert!(app.safe.status().is_none());
    }

    #[test]
    fn a_crash_while_holding_the_session_does_not_break_it() {
        let app = App::for_tests();
        let _ = guard(&app, "test", || {
            let _session = app.session.lock().unwrap();
            panic!("boom");
        });
        assert!(app.session.lock().is_ok());
    }

    #[test]
    fn short_sessions_in_a_row_pause_the_mods() {
        let app = App::for_tests();
        app.safe.session_ended(&app, Duration::from_secs(5));
        app.safe.session_ended(&app, Duration::from_secs(5));
        // A normal session in between: the count starts again.
        app.safe.session_ended(&app, Duration::from_secs(3600));
        app.safe.session_ended(&app, Duration::from_secs(5));
        app.safe.session_ended(&app, Duration::from_secs(5));
        assert!(!app.safe.is_active());
        app.safe.failed_load(&app, "test");
        assert!(app.safe.is_active());
    }

    #[test]
    fn stays_on_across_restarts_but_not_across_versions() {
        let dir = std::env::temp_dir().join(format!("cinder-safe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let app = App::for_tests();
        let safe = SafeMode::load(&dir);
        safe.enter(&app, "Testing.", true);
        assert!(SafeMode::load(&dir).is_active());
        let mut record = safe.status().unwrap();
        record.version = "0.0.1".into();
        std::fs::write(dir.join(FILE), serde_json::to_string(&record).unwrap()).unwrap();
        assert!(!SafeMode::load(&dir).is_active());
        assert!(!dir.join(FILE).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refusal_codes() {
        assert!(is_refusal(4002));
        assert!(!is_refusal(1000));
        assert!(!is_refusal(4004));
    }
}
