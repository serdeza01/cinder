//! Message filters: your own rules for the messages you receive, no code
//! needed. One rule per line, `text => action` or `/regex/ => action`, case
//! ignored:
//!
//! - `hide`: the message disappears;
//! - `spoiler`: it is shown as a spoiler (click to read it);
//! - `notify`: a notification, like keywords;
//! - `mark`: 🔶 in front of it;
//! - anything else: the matched text is replaced by it (`badword => ***`).
//!
//! Your own messages are never filtered. The message logger keeps the
//! original text.

use std::sync::{Arc, Mutex};

use regex::{Regex, RegexBuilder};
use serde_json::{json, Value};

use crate::config::Config;
use crate::state::App;
use crate::util::{one_line, snowflake};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Action {
    Hide,
    Spoiler,
    Notify,
    Mark,
    Replace(String),
}

struct Rule {
    find: Regex,
    action: Action,
}

type Compiled = (Vec<String>, Arc<Vec<Rule>>);
static RULES: Mutex<Option<Compiled>> = Mutex::new(None);

/// After a crash (safe mode): a lock the crashed code held works again.
pub fn clear_poison() {
    RULES.clear_poison();
}

fn parse(line: &str) -> Option<Rule> {
    let (find, action) = line.rsplit_once("=>")?;
    let (find, action) = (find.trim(), action.trim());
    if find.is_empty() || action.is_empty() {
        return None;
    }
    let pattern = match find.strip_prefix('/').and_then(|f| f.strip_suffix('/')) {
        Some(regex) if !regex.is_empty() => regex.to_string(),
        _ => regex::escape(find),
    };
    let find = RegexBuilder::new(&pattern).case_insensitive(true).size_limit(1 << 20).build().ok()?;
    let action = match action.to_ascii_lowercase().as_str() {
        "hide" => Action::Hide,
        "spoiler" => Action::Spoiler,
        "notify" => Action::Notify,
        "mark" => Action::Mark,
        _ => Action::Replace(action.replace("\\n", "\n")),
    };
    Some(Rule { find, action })
}

/// The rules of the settings, compiled once for as long as they don't change.
fn rules(cfg: &Config) -> Option<Arc<Vec<Rule>>> {
    if !cfg.mods.message_filters || cfg.filters.rules.is_empty() {
        return None;
    }
    let mut cache = RULES.lock().unwrap();
    if let Some((key, rules)) = cache.as_ref() {
        if *key == cfg.filters.rules {
            return Some(rules.clone());
        }
    }
    let rules = Arc::new(cfg.filters.rules.iter().filter_map(|l| parse(l)).collect::<Vec<_>>());
    *cache = Some((cfg.filters.rules.clone(), rules.clone()));
    Some(rules)
}

/// The rules that apply to `msg` here (none for your own messages).
fn rules_for(app: &App, msg: &Value) -> Option<Arc<Vec<Rule>>> {
    if snowflake(&msg["author"]["id"]).is_some_and(|a| Some(a) == app.self_id()) {
        return None;
    }
    let cfg = crate::settings::scopes::config_here(app, snowflake(&msg["channel_id"]), snowflake(&msg["guild_id"]));
    rules(&cfg)
}

/// Should this message disappear?
pub fn hides(app: &App, msg: &Value) -> bool {
    let Some(content) = msg["content"].as_str() else { return false };
    let hide = rules_for(app, msg)
        .is_some_and(|rules| rules.iter().any(|r| r.action == Action::Hide && r.find.is_match(content)));
    if hide {
        app.health.acted("filters");
    }
    hide
}

/// Applies the other rules to a message. `live`: a new message (notifications
/// only then). Returns whether the message changed.
pub fn apply(app: &App, msg: &mut Value, live: bool) -> bool {
    let Some(rules) = rules_for(app, msg) else { return false };
    let Some(original) = msg["content"].as_str().map(str::to_string) else { return false };
    let mut text = original.clone();
    let (mut spoiler, mut mark) = (false, false);
    for rule in rules.iter() {
        if !rule.find.is_match(&original) {
            continue;
        }
        match &rule.action {
            Action::Hide => {}
            Action::Spoiler => spoiler = true,
            Action::Mark => mark = true,
            Action::Notify if live => notify(app, msg, &original),
            Action::Notify => {}
            Action::Replace(with) => text = rule.find.replace_all(&text, regex::NoExpand(with)).into_owned(),
        }
    }
    if spoiler && !text.trim().is_empty() {
        text = format!("||{text}||");
    }
    if mark {
        text = format!("🔶 {text}");
    }
    if text == original {
        return false;
    }
    msg["content"] = json!(text);
    app.health.acted("filters");
    true
}

fn notify(app: &App, msg: &Value, content: &str) {
    let who = msg["author"]["global_name"].as_str().or_else(|| msg["author"]["username"].as_str()).unwrap_or("Someone");
    app.notify("🔔 Message filter", &format!("{who}: {}", one_line(content, 120)));
    app.health.acted("filters");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_with(rules: &[&str]) -> Arc<App> {
        let app = App::for_tests();
        crate::settings::update(&app, |c| {
            c.mods.message_filters = true;
            c.filters.rules = rules.iter().map(|r| r.to_string()).collect();
        });
        app
    }

    fn msg(content: &str) -> Value {
        json!({ "id": "1", "channel_id": "2", "content": content, "author": { "id": "3", "username": "friend" } })
    }

    #[test]
    fn reads_rules() {
        assert_eq!(parse("crypto => hide").unwrap().action, Action::Hide);
        assert_eq!(parse("/b(a|u)d/ => ***").unwrap().action, Action::Replace("***".into()));
        assert!(parse("/b(a|u)d/ => ***").unwrap().find.is_match("BUD"));
        assert!(
            parse("a.b => mark").unwrap().find.is_match("A.B") && !parse("a.b => mark").unwrap().find.is_match("axb")
        );
        assert!(parse("no arrow").is_none());
        assert!(parse(" => hide").is_none());
        assert!(parse("/(unclosed/ => hide").is_none());
    }

    #[test]
    fn hides_censors_spoils_and_marks() {
        let app = app_with(&["free nitro => hide", "darn => d**n", "ending => spoiler", "/urgent|asap/ => mark"]);
        assert!(hides(&app, &msg("FREE NITRO here")));
        assert!(!hides(&app, &msg("nitro is free")));
        let mut m = msg("darn, the ending was asap");
        assert!(apply(&app, &mut m, true));
        assert_eq!(m["content"], "🔶 ||d**n, the ending was asap||");
        let mut plain = msg("nothing here");
        assert!(!apply(&app, &mut plain, true));
        // $ in a replacement is kept as it is.
        let app = app_with(&["price => $1"]);
        let mut m = msg("the price");
        apply(&app, &mut m, false);
        assert_eq!(m["content"], "the $1");
    }

    #[test]
    fn own_messages_and_turned_off_filters_are_left_alone() {
        let app = app_with(&["x => hide"]);
        app.session.lock().unwrap().self_id = Some(3);
        assert!(!hides(&app, &msg("x")));
        let app = app_with(&["x => hide"]);
        crate::settings::update(&app, |c| c.mods.message_filters = false);
        assert!(!hides(&app, &msg("x")));
    }

    #[test]
    fn notifies_new_messages_only() {
        let app = app_with(&["ping => notify"]);
        apply(&app, &mut msg("ping"), false);
        assert!(app.take_notices().is_empty());
        apply(&app, &mut msg("ping"), true);
        assert_eq!(app.take_notices().len(), 1);
    }
}
