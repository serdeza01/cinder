//! Reminders: right-click a message → Apps → cinder → Remind me.
//!
//! At the chosen time, a notification and a message from cinder's app (only
//! you see it, in the chat you were last in) bring the message back, with a
//! link to it. Nothing is sent to Discord. Reminders are kept in
//! `reminders.json`, so they survive a restart: one whose time passed while
//! cinder was closed shows at the next start.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{Date, Month, OffsetDateTime, Time};
use tracing::{info, warn};

use crate::state::App;
use crate::util::{one_line, snowflake};

const FILE: &str = "reminders.json";
/// How often due reminders are looked for.
const TICK: Duration = Duration::from_secs(15);
/// A reminder Discord could not show is dropped after this (the notification was shown).
const GIVE_UP_AFTER: i64 = 86_400;
const MAX_DRAFTS: usize = 100;
const MAX_REMINDERS: usize = 200;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reminder {
    pub id: u64,
    /// Unix time.
    pub due: i64,
    pub channel_id: u64,
    #[serde(default)]
    pub guild_id: Option<u64>,
    pub message_id: u64,
    /// Who wrote the message.
    #[serde(default)]
    pub author: String,
    /// The start of the message.
    #[serde(default)]
    pub snippet: String,
    /// The notification was shown; the message in Discord is still to show.
    #[serde(default)]
    pub notified: bool,
}

impl Reminder {
    pub fn link(&self) -> String {
        let guild = self.guild_id.map(|g| g.to_string()).unwrap_or_else(|| "@me".into());
        format!("https://discord.com/channels/{guild}/{}/{}", self.channel_id, self.message_id)
    }

    /// "Alex: see you at 8" (or what the message holds when it has no text).
    pub fn summary(&self, width: usize) -> String {
        let who = if self.author.is_empty() { "Someone" } else { &self.author };
        let text = if self.snippet.is_empty() { "a message" } else { &self.snippet };
        one_line(&format!("{who}: {text}"), width)
    }
}

/// What is known about a message between "Remind me" and the chosen time.
#[derive(Debug, Clone, Default)]
pub struct Draft {
    pub channel_id: u64,
    pub guild_id: Option<u64>,
    pub author: String,
    pub snippet: String,
}

impl Draft {
    /// From a message object, as Phoenix sends it with the command.
    pub fn of(message: &Value, channel_id: u64, guild_id: Option<u64>) -> Self {
        let author = &message["author"];
        let author = author["global_name"].as_str().or_else(|| author["username"].as_str()).unwrap_or_default();
        let content = message["content"].as_str().unwrap_or_default();
        let snippet = if !content.trim().is_empty() {
            one_line(content, 150)
        } else if message["attachments"].as_array().is_some_and(|a| !a.is_empty()) {
            "📎 a file".to_string()
        } else if message["embeds"].as_array().is_some_and(|e| !e.is_empty()) {
            "an embed".to_string()
        } else {
            String::new()
        };
        Draft {
            channel_id: snowflake(&message["channel_id"]).unwrap_or(channel_id),
            guild_id,
            author: author.to_string(),
            snippet,
        }
    }
}

pub struct Reminders {
    file: Option<PathBuf>,
    list: Mutex<Vec<Reminder>>,
    drafts: Mutex<HashMap<u64, Draft>>,
    /// The chat you were last in (opened, typed or sent something).
    last_channel: AtomicU64,
}

fn unix_now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

impl Reminders {
    pub fn load(root: &Path) -> Self {
        let file = root.join(FILE);
        let list = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Reminders {
            file: Some(file),
            list: Mutex::new(list),
            drafts: Default::default(),
            last_channel: AtomicU64::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Reminder>> {
        self.list.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, list: &[Reminder]) {
        let Some(file) = &self.file else { return };
        match serde_json::to_vec_pretty(list) {
            Ok(bytes) => {
                if let Err(e) = std::fs::write(file, bytes) {
                    warn!("cannot save {FILE}: {e}");
                }
            }
            Err(e) => warn!("cannot save {FILE}: {e}"),
        }
    }

    /// Remembers a message until a time is chosen for it.
    pub fn draft(&self, message_id: u64, draft: Draft) {
        let mut drafts = self.drafts.lock().unwrap_or_else(|e| e.into_inner());
        if drafts.len() >= MAX_DRAFTS {
            drafts.clear();
        }
        drafts.insert(message_id, draft);
    }

    /// A reminder for a message at `due` (unix time).
    pub fn add(&self, message_id: u64, due: i64) -> Option<Reminder> {
        let draft = self.drafts.lock().unwrap_or_else(|e| e.into_inner()).get(&message_id).cloned()?;
        let reminder = Reminder {
            id: crate::plugins::commands::next_snowflake(),
            due,
            channel_id: draft.channel_id,
            guild_id: draft.guild_id,
            message_id,
            author: draft.author,
            snippet: draft.snippet,
            notified: false,
        };
        let mut list = self.lock();
        if list.len() >= MAX_REMINDERS {
            return None;
        }
        list.push(reminder.clone());
        list.sort_by_key(|r| r.due);
        self.save(&list);
        info!("reminder set");
        Some(reminder)
    }

    pub fn cancel(&self, id: u64) -> bool {
        let mut list = self.lock();
        let before = list.len();
        list.retain(|r| r.id != id);
        let removed = list.len() != before;
        if removed {
            self.save(&list);
        }
        removed
    }

    /// Every reminder still to show, the soonest first.
    pub fn upcoming(&self) -> Vec<Reminder> {
        self.lock().clone()
    }

    fn due(&self, now: i64) -> Vec<Reminder> {
        self.lock().iter().filter(|r| r.due <= now).cloned().collect()
    }

    fn mark_notified(&self, id: u64) {
        let mut list = self.lock();
        if let Some(r) = list.iter_mut().find(|r| r.id == id) {
            r.notified = true;
            self.save(&list);
        }
    }

    /// You opened, typed in or sent to this chat.
    pub fn saw_channel(&self, channel_id: u64) {
        self.last_channel.store(channel_id, Ordering::Relaxed);
    }

    pub fn last_channel(&self) -> Option<u64> {
        Some(self.last_channel.load(Ordering::Relaxed)).filter(|c| *c != 0)
    }
}

// ---- When ----

fn at(date: Date, hour: u8, minute: u8, now: OffsetDateTime) -> Option<OffsetDateTime> {
    Some(date.with_time(Time::from_hms(hour, minute, 0).ok()?).assume_offset(now.offset()))
}

/// The quick choices offered as buttons.
pub fn preset(choice: &str, now: OffsetDateTime) -> Option<OffsetDateTime> {
    let tomorrow = now.date().next_day()?;
    match choice {
        "1h" => Some(now + time::Duration::hours(1)),
        "3h" => Some(now + time::Duration::hours(3)),
        "evening" => at(now.date(), 20, 0, now).filter(|t| *t > now),
        "tomorrow-evening" => at(tomorrow, 20, 0, now),
        "tomorrow" => at(tomorrow, 9, 0, now),
        _ => None,
    }
}

/// The evening button: this evening, or tomorrow's when it is late.
pub fn evening_choice(now: OffsetDateTime) -> (&'static str, &'static str) {
    if now.hour() < 19 {
        ("This evening (20:00)", "evening")
    } else {
        ("Tomorrow evening (20:00)", "tomorrow-evening")
    }
}

/// A duration such as `30m`, `2h`, `1h 30m`, `1d2h`, `2 hours`, `1w`. Every number
/// has its unit: `18h30` is a time of day.
fn duration(text: &str) -> Option<time::Duration> {
    static PART: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d{1,4})\s*([a-z]*)\s*").unwrap());
    let mut total = time::Duration::ZERO;
    let mut rest = text;
    while !rest.is_empty() {
        let c = PART.captures(rest).filter(|c| c.get(0).unwrap().start() == 0)?;
        let n: i64 = c[1].parse().ok()?;
        let unit = match &c[2] {
            "w" | "wk" | "week" | "weeks" => time::Duration::weeks(1),
            "d" | "day" | "days" => time::Duration::days(1),
            "h" | "hr" | "hrs" | "hour" | "hours" => time::Duration::hours(1),
            "m" | "min" | "mins" | "minute" | "minutes" => time::Duration::minutes(1),
            _ => return None,
        };
        total += unit * n as i32;
        rest = &rest[c.get(0).unwrap().end()..];
    }
    (total > time::Duration::ZERO).then_some(total)
}

/// What can be typed in "Other…": a duration (`45m`, `2h`, `1h30m`, `3d`), a
/// time (`18:30`, `18h30`, `6pm`, `tomorrow 9:00`) or a date
/// (`2026-12-24`, `2026-12-24 10:00`). `now` is the local time.
pub fn parse_when(text: &str, now: OffsetDateTime) -> Option<OffsetDateTime> {
    static CLOCK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:(today|tonight|tomorrow)\s*)?(?:at\s*)?(?:(\d{1,2})(?:[:h](\d{2})|\s*(am|pm)))$").unwrap()
    });
    static DATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\d{4})-(\d{1,2})-(\d{1,2})(?:\s+(?:at\s*)?(\d{1,2})[:h](\d{2}))?$").unwrap());
    let text = text.trim().to_lowercase();
    let text = text.strip_prefix("in ").unwrap_or(&text).trim();
    let when = match text {
        "tomorrow" => preset("tomorrow", now),
        "tonight" | "this evening" => at(now.date(), 20, 0, now).filter(|t| *t > now),
        _ => {
            if let Some(d) = duration(text) {
                Some(now + d)
            } else if let Some(c) = CLOCK.captures(text) {
                let mut hour: u8 = c[2].parse().ok()?;
                let minute: u8 = c.get(3).map_or(Some(0), |m| m.as_str().parse().ok())?;
                match c.get(4).map(|m| m.as_str()) {
                    Some(_) if !(1..=12).contains(&hour) => return None,
                    Some("pm") if hour != 12 => hour += 12,
                    Some("am") if hour == 12 => hour = 0,
                    _ => {}
                }
                let day = c.get(1).map(|m| m.as_str());
                let date = if day == Some("tomorrow") { now.date().next_day()? } else { now.date() };
                let t = at(date, hour, minute, now)?;
                // A time already past today: tomorrow at that time.
                if t <= now && day.is_none() {
                    at(now.date().next_day()?, hour, minute, now)
                } else {
                    Some(t)
                }
            } else if let Some(c) = DATE.captures(text) {
                let month = Month::try_from(c[2].parse::<u8>().ok()?).ok()?;
                let date = Date::from_calendar_date(c[1].parse().ok()?, month, c[3].parse().ok()?).ok()?;
                let hour = c.get(4).map_or(Some(9), |m| m.as_str().parse().ok())?;
                let minute = c.get(5).map_or(Some(0), |m| m.as_str().parse().ok())?;
                at(date, hour, minute, now)
            } else {
                None
            }
        }
    }?;
    // In the future, and within a year.
    (when > now && when - now <= time::Duration::days(366)).then_some(when)
}

// ---- Delivery ----

/// Shows the reminders whose time came.
pub async fn run(app: Arc<App>) {
    loop {
        deliver_due(&app);
        tokio::time::sleep(TICK).await;
    }
}

fn deliver_due(app: &Arc<App>) {
    let now = unix_now();
    for r in app.reminders.due(now) {
        if !r.notified {
            let late = if now - r.due > 120 { " (cinder was closed at the time)" } else { "" };
            app.notify(&format!("⏰ Reminder{late}"), &r.summary(200));
            app.reminders.mark_notified(r.id);
        }
        let connected = app.injector.lock().unwrap().is_some() && !app.safe.is_active();
        if connected {
            crate::plugins::discord_app::show_reminder(app, &r);
            app.reminders.cancel(r.id);
        } else if now - r.due > GIVE_UP_AFTER {
            app.reminders.cancel(r.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use time::macros::datetime;

    // A Thursday afternoon, in a time zone at UTC+1.
    const NOW: OffsetDateTime = datetime!(2026-12-10 15:20 +1);

    fn when(text: &str) -> Option<OffsetDateTime> {
        parse_when(text, NOW)
    }

    #[test]
    fn reads_durations() {
        assert_eq!(when("30m"), Some(NOW + time::Duration::minutes(30)));
        assert_eq!(when("in 2 hours"), Some(NOW + time::Duration::hours(2)));
        assert_eq!(when("1h30m"), Some(NOW + time::Duration::minutes(90)));
        assert_eq!(when("1h30"), Some(datetime!(2026-12-11 01:30 +1)), "a time of day, like 18h30");
        assert_eq!(when("1d 2h"), Some(NOW + time::Duration::hours(26)));
        assert_eq!(when("1w"), Some(NOW + time::Duration::days(7)));
        assert_eq!(when("2H"), Some(NOW + time::Duration::hours(2)));
        assert_eq!(when("0m"), None);
        assert_eq!(when("5 parsecs"), None);
        assert_eq!(when("400d"), None, "more than a year");
    }

    #[test]
    fn reads_times_and_dates() {
        assert_eq!(when("18:30"), Some(datetime!(2026-12-10 18:30 +1)));
        assert_eq!(when("18h30"), Some(datetime!(2026-12-10 18:30 +1)));
        assert_eq!(when("6pm"), Some(datetime!(2026-12-10 18:00 +1)));
        assert_eq!(when("12 am"), Some(datetime!(2026-12-11 00:00 +1)));
        assert_eq!(when("9:00"), Some(datetime!(2026-12-11 09:00 +1)), "already past today: tomorrow");
        assert_eq!(when("tomorrow 9:00"), Some(datetime!(2026-12-11 09:00 +1)));
        assert_eq!(when("tomorrow at 7pm"), Some(datetime!(2026-12-11 19:00 +1)));
        assert_eq!(when("tomorrow"), Some(datetime!(2026-12-11 09:00 +1)));
        assert_eq!(when("tonight"), Some(datetime!(2026-12-10 20:00 +1)));
        assert_eq!(when("2026-12-24"), Some(datetime!(2026-12-24 09:00 +1)));
        assert_eq!(when("2026-12-24 10:00"), Some(datetime!(2026-12-24 10:00 +1)));
        assert_eq!(when("today 10:00"), None, "past");
        assert_eq!(when("2025-01-01"), None, "past");
        assert_eq!(when("25:00"), None);
        assert_eq!(when("13pm"), None);
        assert_eq!(when("2026-02-30"), None);
        assert_eq!(when(""), None);
    }

    #[test]
    fn presets_follow_the_clock() {
        assert_eq!(preset("evening", NOW), Some(datetime!(2026-12-10 20:00 +1)));
        assert_eq!(preset("tomorrow", NOW), Some(datetime!(2026-12-11 09:00 +1)));
        assert_eq!(evening_choice(NOW).1, "evening");
        let late = datetime!(2026-12-10 21:00 +1);
        assert_eq!(preset("evening", late), None);
        assert_eq!(evening_choice(late).1, "tomorrow-evening");
        assert_eq!(preset("tomorrow-evening", late), Some(datetime!(2026-12-11 20:00 +1)));
        assert_eq!(preset("nope", NOW), None);
    }

    #[test]
    fn keeps_reminders_across_a_restart() {
        let dir = std::env::temp_dir().join(format!("cinder-reminders-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let reminders = Reminders::load(&dir);
        assert!(reminders.add(7, 100).is_none(), "no draft: nothing is known about the message");
        let msg = json!({ "id": "7", "channel_id": "3", "content": "see you\nat 8", "author": { "id": "1", "username": "alex", "global_name": "Alex" } });
        reminders.draft(7, Draft::of(&msg, 3, Some(9)));
        let later = reminders.add(7, 2000).unwrap();
        let sooner = reminders.add(7, 1000).unwrap();
        assert_eq!(later.summary(100), "Alex: see you ↵ at 8");
        assert_eq!(later.link(), "https://discord.com/channels/9/3/7");

        let again = Reminders::load(&dir);
        let list = again.upcoming();
        assert_eq!(list.iter().map(|r| r.id).collect::<Vec<_>>(), vec![sooner.id, later.id], "soonest first");
        assert_eq!(again.due(1500).len(), 1);
        again.mark_notified(sooner.id);
        assert!(Reminders::load(&dir).upcoming()[0].notified);
        assert!(again.cancel(sooner.id) && !again.cancel(sooner.id));
        assert_eq!(Reminders::load(&dir).upcoming().len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn describes_messages_without_text() {
        let file = json!({ "content": "", "attachments": [{ "id": "1" }], "author": { "username": "sam" } });
        assert_eq!(Draft::of(&file, 3, None).snippet, "📎 a file");
        let empty = Draft { channel_id: 3, ..Default::default() };
        let r = Reminder {
            id: 1,
            due: 0,
            channel_id: 3,
            guild_id: None,
            message_id: 4,
            author: empty.author,
            snippet: empty.snippet,
            notified: false,
        };
        assert_eq!(r.summary(50), "Someone: a message");
        assert_eq!(r.link(), "https://discord.com/channels/@me/3/4");
    }

    #[test]
    fn shows_due_reminders_once_and_keeps_them_until_discord_is_there() {
        let app = App::for_tests();
        let msg = json!({ "id": "7", "channel_id": "3", "content": "hi", "author": { "username": "alex" } });
        app.reminders.draft(7, Draft::of(&msg, 3, None));
        app.reminders.add(7, unix_now() - 5).unwrap();
        deliver_due(&app);
        assert_eq!(app.take_notices().len(), 1);
        deliver_due(&app);
        assert!(app.take_notices().is_empty(), "notified once");
        assert_eq!(app.reminders.upcoming().len(), 1, "waits for Discord");

        // Discord is connected: shown in the chat, then gone.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        *app.injector.lock().unwrap() = Some(tx);
        app.reminders.saw_channel(11);
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            deliver_due(&app);
            tokio::time::sleep(Duration::from_millis(50)).await;
        });
        let (t, d) = rx.try_recv().unwrap();
        assert_eq!(t, "MESSAGE_CREATE");
        assert_eq!(d["channel_id"], "11", "in the chat you were last in");
        // In the text of the message, or of its panel (rich layout).
        assert!(d.to_string().contains("https://discord.com/channels/@me/3/7"));
        assert!(app.reminders.upcoming().is_empty());
    }
}
