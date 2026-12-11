//! Mod health: when each mod last did something, and the errors caught.
//!
//! Discord updates Phoenix often, and a mod can stop working without a word.
//! For each of the last days you used Discord, cinder keeps which mods did
//! something and how often (`health.json`: mod names and counts, never
//! messages, names or ids). A mod that did something on almost every day and
//! nothing on the last two is flagged on the settings page; when Discord was
//! updated in between, a notification says so too.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::config::Config;
use crate::settings::Mod;

const FILE: &str = "health.json";
/// Days of use kept.
const DAYS_KEPT: usize = 30;
/// Days of use with no action that flag a mod (today never counts: it is not over).
const QUIET_DAYS: usize = 2;
/// Days of use before them needed to know what a mod usually does.
const MIN_HABIT_DAYS: usize = 5;
/// The habit is read from these many days at most (the most recent ones).
const HABIT_DAYS: usize = 20;
/// Share of those days with an action for a mod to be flagged when it stops.
const USUAL_SHARE: f64 = 0.8;
/// A day counts once Discord stayed connected this long.
const DAY_USE: Duration = Duration::from_secs(15 * 60);
const SAVE_EVERY: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
struct Day {
    /// Local date, `YYYY-MM-DD`.
    date: String,
    /// Discord Phoenix's version that day (the last one seen).
    #[serde(default)]
    discord: String,
    /// Discord stayed connected long enough for the day to count.
    #[serde(default)]
    used: bool,
    /// Mods that were on.
    #[serde(default)]
    on: BTreeSet<String>,
    /// How many times each mod did something.
    #[serde(default)]
    acted: BTreeMap<String, u32>,
}

impl Day {
    fn acted(&self, id: &str) -> bool {
        self.acted.get(id).is_some_and(|n| *n > 0)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    days: VecDeque<Day>,
    /// Unix time of each mod's last action.
    #[serde(default)]
    last: BTreeMap<String, i64>,
    /// What the last notification was about (Discord version and mods).
    #[serde(default)]
    notified: String,
}

/// Errors caught in one place (an event, requests to Discord…).
#[derive(Debug, Clone, Copy, Default)]
struct Problems {
    errors: u64,
    crashes: u64,
    last: i64,
}

#[derive(Default)]
struct State {
    saved: Saved,
    since_start: HashMap<String, u64>,
    problems: BTreeMap<String, Problems>,
    /// Since when Discord is connected through cinder.
    connected: Option<Instant>,
    dirty: bool,
    saved_at: Option<Instant>,
}

/// Why a mod is flagged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flag {
    pub id: String,
    /// Discord was updated since the mod last did something.
    pub after_update: bool,
}

pub struct Health {
    file: Option<PathBuf>,
    state: Mutex<State>,
}

fn unix_now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

fn today() -> String {
    let now = crate::journal::local_now();
    format!("{:04}-{:02}-{:02}", now.year(), u8::from(now.month()), now.day())
}

impl State {
    /// The record of `date`, created when the day starts.
    fn day(&mut self, date: &str) -> &mut Day {
        let days = &mut self.saved.days;
        if days.back().is_none_or(|d| d.date != date) {
            let (discord, on) = days.back().map(|d| (d.discord.clone(), d.on.clone())).unwrap_or_default();
            days.push_back(Day { date: date.to_string(), discord, on, ..Default::default() });
            while days.len() > DAYS_KEPT {
                days.pop_front();
            }
        }
        days.back_mut().expect("a day was just added")
    }

    fn acted(&mut self, id: &str, date: &str, now: i64) {
        *self.since_start.entry(id.to_string()).or_default() += 1;
        self.saved.last.insert(id.to_string(), now);
        let used = self.connected.is_some_and(|t| t.elapsed() >= DAY_USE);
        let day = self.day(date);
        *day.acted.entry(id.to_string()).or_default() += 1;
        day.on.insert(id.to_string());
        day.used |= used;
        self.dirty = true;
    }

    fn connected(&mut self, date: &str, discord: Option<String>, on: impl Iterator<Item = String>) {
        self.connected = Some(Instant::now());
        let day = self.day(date);
        if let Some(v) = discord.filter(|v| !v.is_empty()) {
            day.discord = v;
        }
        day.on.extend(on);
        self.dirty = true;
    }
}

/// Mods that usually do something every day and did nothing on the last days
/// of use (today excluded). `on` tells which mods are on now.
fn flags(days: &VecDeque<Day>, today: &str, on: impl Fn(&str) -> bool) -> Vec<Flag> {
    let used: Vec<&Day> = days.iter().filter(|d| d.used && d.date != today).collect();
    if used.len() < QUIET_DAYS + MIN_HABIT_DAYS {
        return Vec::new();
    }
    let (before, quiet) = used.split_at(used.len() - QUIET_DAYS);
    let before = &before[before.len().saturating_sub(HABIT_DAYS)..];
    let mut out = Vec::new();
    for m in Mod::all() {
        let id = m.id();
        if !on(id) || quiet.iter().any(|d| !d.on.contains(id) || d.acted(id)) {
            continue;
        }
        let habit: Vec<&&Day> = before.iter().filter(|d| d.on.contains(id)).collect();
        let active = habit.iter().filter(|d| d.acted(id)).count();
        if habit.len() < MIN_HABIT_DAYS || (active as f64) < USUAL_SHARE * habit.len() as f64 {
            continue;
        }
        let last_version = habit.iter().rev().find(|d| d.acted(id)).map(|d| d.discord.as_str()).unwrap_or_default();
        let after_update =
            !last_version.is_empty() && quiet.iter().any(|d| !d.discord.is_empty() && d.discord != last_version);
        out.push(Flag { id: id.to_string(), after_update });
    }
    out
}

impl Health {
    pub fn load(root: &Path) -> Self {
        let file = root.join(FILE);
        let saved = std::fs::read(&file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        Health { file: Some(file), state: Mutex::new(State { saved, ..Default::default() }) }
    }

    /// Kept in memory only.
    #[cfg(test)]
    pub fn in_memory() -> Self {
        Health { file: None, state: Mutex::new(State::default()) }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // Counters only: what a crash left half-written does no harm.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A mod did something: changed an event or a request, showed an alert…
    pub fn acted(&self, id: &str) {
        debug_assert!(Mod::all().any(|m| m.id() == id), "not a mod: {id}");
        let mut s = self.lock();
        s.acted(id, &today(), unix_now());
        self.save_if_due(s, false);
    }

    /// Discord is connected through cinder (READY or RESUMED).
    pub fn connected(&self, cfg: &Config, discord: Option<String>) {
        let on = Mod::all().filter(|m| m.is_on(cfg)).map(|m| m.id().to_string());
        let mut s = self.lock();
        s.connected(&today(), discord, on);
        self.save_if_due(s, false);
    }

    /// The gateway connection closed.
    pub fn disconnected(&self) {
        let mut s = self.lock();
        s.connected = None;
        self.save_if_due(s, true);
    }

    /// An error was caught in `place` (a crash when `crashed`).
    pub fn problem(&self, place: &str, crashed: bool) {
        let mut s = self.lock();
        let p = s.problems.entry(place.to_string()).or_default();
        p.errors += 1;
        p.crashes += u64::from(crashed);
        p.last = unix_now();
    }

    fn save_if_due(&self, mut s: MutexGuard<'_, State>, now: bool) {
        let Some(file) = &self.file else { return };
        if !s.dirty || (!now && s.saved_at.is_some_and(|t| t.elapsed() < SAVE_EVERY)) {
            return;
        }
        let Ok(bytes) = serde_json::to_vec(&s.saved) else { return };
        s.dirty = false;
        s.saved_at = Some(Instant::now());
        drop(s);
        if let Err(e) = std::fs::write(file, bytes) {
            warn!("cannot save {FILE}: {e}");
        }
    }

    /// Mods that seem to have stopped working.
    pub fn flagged(&self, cfg: &Config) -> Vec<Flag> {
        let on = |id: &str| Mod::find(id).is_some_and(|m| m.is_on(cfg));
        flags(&self.lock().saved.days, &today(), on)
    }

    /// The text of a notification about mods that stopped after an update of
    /// Discord, once for each version and set of mods.
    pub fn notice(&self, cfg: &Config) -> Option<(String, String)> {
        let flagged: Vec<Flag> = self.flagged(cfg).into_iter().filter(|f| f.after_update).collect();
        if flagged.is_empty() {
            return None;
        }
        let mut s = self.lock();
        let version = s.saved.days.back().map(|d| d.discord.clone()).unwrap_or_default();
        let ids: Vec<&str> = flagged.iter().map(|f| f.id.as_str()).collect();
        let key = format!("{version}:{}", ids.join(","));
        if s.saved.notified == key {
            return None;
        }
        s.saved.notified = key;
        s.dirty = true;
        self.save_if_due(s, true);
        let names: Vec<&str> = ids.iter().filter_map(|id| Mod::find(id)).map(|m| m.name()).collect();
        info!("mods quiet since Discord's update: {}", ids.join(", "));
        Some((
            "Some mods may have stopped working".to_string(),
            format!(
                "Since Discord's last update, {} did nothing. Details: cinder's settings → Health.",
                names.join(", ")
            ),
        ))
    }

    /// For the settings page: every mod that is on, and the errors caught.
    pub fn status(&self, cfg: &Config) -> Value {
        let flagged = self.flagged(cfg);
        let today = today();
        let s = self.lock();
        let days: Vec<&Day> = s.saved.days.iter().filter(|d| d.used && d.date != today).collect();
        let recent = &days[days.len().saturating_sub(HABIT_DAYS)..];
        let today_day = s.saved.days.back().filter(|d| d.date == today);
        let mods: Vec<Value> = Mod::all()
            .filter(|m| m.is_on(cfg))
            .map(|m| {
                let id = m.id();
                let flag = flagged.iter().find(|f| f.id == id);
                json!({
                    "id": id,
                    "name": m.name(),
                    "last": s.saved.last.get(id),
                    "today": today_day.and_then(|d| d.acted.get(id)).copied().unwrap_or(0),
                    "since_start": s.since_start.get(id).copied().unwrap_or(0),
                    "days_on": recent.iter().filter(|d| d.on.contains(id)).count(),
                    "days_active": recent.iter().filter(|d| d.acted(id)).count(),
                    "flag": flag.map(|f| if f.after_update { "update" } else { "quiet" }),
                })
            })
            .collect();
        let problems: Vec<Value> = s
            .problems
            .iter()
            .map(|(place, p)| json!({ "place": place, "errors": p.errors, "crashes": p.crashes, "last": p.last }))
            .collect();
        json!({
            "discord": s.saved.days.back().map(|d| d.discord.clone()).filter(|v| !v.is_empty()),
            "days_used": days.len(),
            "mods": mods,
            "problems": problems,
        })
    }

    /// For bug reports: flagged mods, quiet mods and errors, in a few lines.
    pub fn report(&self, cfg: &Config) -> String {
        let flagged = self.flagged(cfg);
        let s = self.lock();
        let mut text = String::new();
        if !flagged.is_empty() {
            let list: Vec<String> = flagged
                .iter()
                .map(|f| if f.after_update { format!("{} (since a Discord update)", f.id) } else { f.id.clone() })
                .collect();
            text.push_str(&format!("Flagged mods: {}\n", list.join(", ")));
        }
        let quiet: Vec<&str> =
            Mod::all().filter(|m| m.is_on(cfg) && !s.since_start.contains_key(m.id())).map(|m| m.id()).collect();
        if !quiet.is_empty() {
            text.push_str(&format!("Mods on that did nothing since start: {}\n", quiet.join(", ")));
        }
        for (place, p) in &s.problems {
            text.push_str(&format!("Errors in {place}: {} ({} crashes)\n", p.errors, p.crashes));
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(date: &str, discord: &str, on: &[&str], acted: &[&str]) -> Day {
        Day {
            date: date.to_string(),
            discord: discord.to_string(),
            used: true,
            on: on.iter().map(|s| s.to_string()).collect(),
            acted: acted.iter().map(|s| (s.to_string(), 3)).collect(),
        }
    }

    fn history(days: Vec<Day>) -> VecDeque<Day> {
        days.into_iter().collect()
    }

    #[test]
    fn a_mod_that_stops_after_an_update_is_flagged() {
        let mut days: Vec<Day> = (1..=8)
            .map(|i| day(&format!("2026-12-0{i}"), "1.0", &["logger", "devices"], &["logger", "devices"]))
            .collect();
        days.push(day("2026-12-10", "1.1", &["logger", "devices"], &["devices"]));
        days.push(day("2026-12-11", "1.1", &["logger", "devices"], &["devices"]));
        let found = flags(&history(days), "2026-12-12", |_| true);
        assert_eq!(found, vec![Flag { id: "logger".into(), after_update: true }]);
    }

    #[test]
    fn nothing_is_flagged_without_enough_days_or_habit() {
        let few: Vec<Day> = (1..=5).map(|i| day(&format!("2026-12-0{i}"), "1.0", &["logger"], &["logger"])).collect();
        assert!(flags(&history(few), "2026-12-12", |_| true).is_empty(), "not enough days");

        // Acts one day in two: two quiet days are normal.
        let mut rare: Vec<Day> = (1..=8)
            .map(|i| day(&format!("2026-12-0{i}"), "1.0", &["keywords"], if i % 2 == 0 { &["keywords"] } else { &[] }))
            .collect();
        rare.push(day("2026-12-10", "1.0", &["keywords"], &[]));
        rare.push(day("2026-12-11", "1.0", &["keywords"], &[]));
        assert!(flags(&history(rare), "2026-12-12", |_| true).is_empty());
    }

    #[test]
    fn today_mods_turned_off_and_unused_days_do_not_count() {
        let mut days: Vec<Day> =
            (1..=8).map(|i| day(&format!("2026-12-0{i}"), "1.0", &["logger"], &["logger"])).collect();
        days.push(day("2026-12-10", "1.0", &["logger"], &[]));
        let mut today = day("2026-12-11", "1.0", &["logger"], &[]);
        assert!(flags(&history([days.clone(), vec![today.clone()]].concat()), "2026-12-11", |_| true).is_empty());

        // The same day once over: flagged, without an update of Discord.
        let found = flags(&history([days.clone(), vec![today.clone()]].concat()), "2026-12-12", |_| true);
        assert_eq!(found, vec![Flag { id: "logger".into(), after_update: false }]);

        // Turned off now, or off on one of the quiet days: not flagged.
        assert!(flags(&history([days.clone(), vec![today.clone()]].concat()), "2026-12-12", |_| false).is_empty());
        today.on.clear();
        assert!(flags(&history([days.clone(), vec![today.clone()]].concat()), "2026-12-12", |_| true).is_empty());

        // A day where Discord was barely open does not count.
        today = day("2026-12-11", "1.0", &["logger"], &[]);
        today.used = false;
        assert!(flags(&history([days, vec![today]].concat()), "2026-12-12", |_| true).is_empty());
    }

    #[test]
    fn counts_actions_per_day_and_keeps_a_month() {
        let mut s = State::default();
        for i in 0..40 {
            s.acted("logger", &format!("day-{i:02}"), 1000 + i);
        }
        s.acted("logger", "day-39", 2000);
        assert_eq!(s.saved.days.len(), DAYS_KEPT);
        assert_eq!(s.saved.days.back().unwrap().acted["logger"], 2);
        assert_eq!(s.since_start["logger"], 41);
        assert_eq!(s.saved.last["logger"], 2000);
        assert!(!s.saved.days.back().unwrap().used, "not connected long enough");
    }

    #[test]
    fn a_new_day_keeps_the_version_and_the_mods_on() {
        let mut s = State::default();
        s.connected("2026-12-01", Some("1.2".into()), ["logger".to_string()].into_iter());
        s.acted("devices", "2026-12-02", 1);
        let day = s.saved.days.back().unwrap();
        assert_eq!(day.discord, "1.2");
        assert!(day.on.contains("logger") && day.on.contains("devices"));
    }

    #[test]
    fn notifies_once_per_update_and_saves() {
        let dir = std::env::temp_dir().join(format!("cinder-health-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let health = Health::load(&dir);
        let cfg = Config::default();
        let on: Vec<&str> = Mod::all().filter(|m| m.is_on(&cfg)).map(|m| m.id()).collect();
        let id = on[0];
        {
            let mut s = health.lock();
            for i in 1..=8 {
                s.saved.days.push_back(day(&format!("2000-01-0{i}"), "1.0", &on, &on));
            }
            let others: Vec<&str> = on[1..].to_vec();
            s.saved.days.push_back(day("2000-01-10", "1.1", &on, &others));
            s.saved.days.push_back(day("2000-01-11", "1.1", &on, &others));
            s.dirty = true;
        }
        let (_, text) = health.notice(&cfg).expect("a notification");
        assert!(text.contains(Mod::find(id).unwrap().name()));
        assert!(health.notice(&cfg).is_none(), "once");
        let again = Health::load(&dir);
        assert!(again.notice(&cfg).is_none(), "remembered after a restart");
        assert_eq!(again.status(&cfg)["days_used"], 10);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn problems_are_counted_by_place() {
        let health = Health::in_memory();
        health.problem("MESSAGE_CREATE", true);
        health.problem("MESSAGE_CREATE", false);
        let status = health.status(&Config::default());
        assert_eq!(status["problems"][0]["errors"], 2);
        assert_eq!(status["problems"][0]["crashes"], 1);
        assert!(health.report(&Config::default()).contains("Errors in MESSAGE_CREATE: 2 (1 crashes)"));
    }
}
