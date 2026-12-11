//! The last lines of cinder's log, kept in memory for the settings page and
//! bug reports. They are the lines of `cinder.log`, which never contain
//! message contents, tokens or request headers.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{Mutex, OnceLock};

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::layer::Context;

const KEPT: usize = 500;
const MAX_LINE: usize = 600;

static LINES: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
static OFFSET: OnceLock<time::UtcOffset> = OnceLock::new();

/// Reads the local time zone. Must run before cinder starts other threads
/// (the system call is not safe otherwise on macOS).
pub fn init_time_zone() {
    let _ = OFFSET.set(time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC));
}

/// The local time, in the time zone read at start.
pub fn local_now() -> time::OffsetDateTime {
    time::OffsetDateTime::now_utc().to_offset(OFFSET.get().copied().unwrap_or(time::UtcOffset::UTC))
}

fn clock() -> String {
    let now = local_now();
    format!("{:02}:{:02}:{:02}", now.hour(), now.minute(), now.second())
}

fn push(line: String) {
    let mut lines = LINES.lock().unwrap_or_else(|e| e.into_inner());
    if lines.len() == KEPT {
        lines.pop_front();
    }
    lines.push_back(line);
}

/// The kept lines, oldest first.
pub fn recent() -> Vec<String> {
    LINES.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
}

#[derive(Default)]
struct Fields {
    message: String,
    rest: String,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            let _ = write!(self.rest, " {}={value}", field.name());
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            let _ = write!(self.rest, " {}={value:?}", field.name());
        }
    }
}

/// Keeps the info, warning and error lines that pass cinder's log filter.
pub struct Layer;

impl<S: Subscriber> tracing_subscriber::Layer<S> for Layer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let level = *event.metadata().level();
        // More detailed levels compare greater.
        if level > Level::INFO {
            return;
        }
        let mut fields = Fields::default();
        event.record(&mut fields);
        let mut line = format!("{} {:>5} {}{}", clock(), level, fields.message, fields.rest);
        if line.len() > MAX_LINE {
            let mut cut = MAX_LINE;
            while !line.is_char_boundary(cut) {
                cut -= 1;
            }
            line.truncate(cut);
            line.push('…');
        }
        push(line);
    }
}

/// Logs crashes (panics) like other errors, so that they reach `cinder.log`,
/// the settings page and bug reports. Safe mode catches the crashes of mods.
pub fn log_crashes() {
    std::panic::set_hook(Box::new(|info| {
        let place = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let payload = info.payload();
        let what = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_default();
        let what: String = what.chars().take(300).collect();
        tracing::error!("crash at {place}: {what}");
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn keeps_info_and_above_and_the_newest_lines() {
        let subscriber = tracing_subscriber::registry().with(Layer);
        tracing::subscriber::with_default(subscriber, || {
            tracing::debug!("not kept");
            tracing::info!(port = 47815, "journal test line");
            for i in 0..KEPT {
                tracing::warn!("filler {i}");
            }
            tracing::error!("journal last line");
        });
        let lines = recent();
        assert_eq!(lines.len(), KEPT);
        assert!(lines.last().unwrap().ends_with("ERROR journal last line"));
        assert!(!lines.iter().any(|l| l.contains("not kept")));
        assert!(!lines.iter().any(|l| l.contains("journal test line")), "pushed out by newer lines");
    }
}
