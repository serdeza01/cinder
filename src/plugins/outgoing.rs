//! Messages you send or edit, on their way to Discord.
//!
//! The text goes through the mods in this order: tags (`;;name`), your
//! replacement rules, timestamps (`[18:30]`), emojis you cannot use (Fake
//! Nitro), clean links, then code blocks lose their common indentation.
//! Code (`inline` and ``` blocks) is left alone by everything but the last
//! step. Replies can stop mentioning their author, and file names can be
//! made anonymous. Messages with files (multipart) are handled too.

use std::sync::{LazyLock, Mutex};

use bytes::Bytes;
use hyper::header::{self, HeaderMap};
use regex::Regex;
use serde_json::{json, Value};

use crate::config::Config;
use crate::plugins::{clean_links, guilds};
use crate::state::App;

/// The JSON body of a message being sent or edited, changed by the mods that
/// act on outgoing messages. Returned unchanged when no mod changes it.
pub fn rewrite(app: &App, headers: &HeaderMap, body: Bytes, channel_id: Option<u64>) -> Bytes {
    // Without the mods turned off in this chat or its server.
    let cfg = crate::settings::scopes::config_here(app, channel_id, None);
    let content_type = headers.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or_default();
    if content_type.starts_with("application/json") {
        let Ok(mut payload) = serde_json::from_slice::<Value>(&body) else { return body };
        if !payload.is_object() {
            return body;
        }
        if !transform(app, &cfg, channel_id, &mut payload) {
            return body;
        }
        return serde_json::to_vec(&payload).map(Bytes::from).unwrap_or(body);
    }
    if content_type.starts_with("multipart/form-data") {
        if let Some(out) = rewrite_multipart(app, &cfg, channel_id, content_type, &body) {
            return Bytes::from(out);
        }
    }
    body
}

/// The upload slots asked before sending files (`POST /channels/x/attachments`):
/// their names are made anonymous too, so that nothing shows the real one.
pub fn rewrite_upload_slots(app: &App, body: Bytes, channel_id: u64) -> Bytes {
    if !crate::settings::scopes::config_here(app, Some(channel_id), None).mods.anonymise_files {
        return body;
    }
    let Ok(mut payload) = serde_json::from_slice::<Value>(&body) else { return body };
    if !payload.is_object() {
        return body;
    }
    let mut changed = false;
    for file in payload.get_mut("files").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(name) = file["filename"].as_str() {
            file["filename"] = json!(anonymous_name(app, name));
            changed = true;
        }
    }
    if !changed {
        return body;
    }
    app.health.acted("anonymise");
    serde_json::to_vec(&payload).map(Bytes::from).unwrap_or(body)
}

/// Does Fake Nitro's emoji picker need READY to change?
pub fn wants_ready_patch(app: &App) -> bool {
    let cfg = app.cfg();
    cfg.mods.fake_nitro && cfg.fake_nitro.unlock_picker && !guilds::has_nitro(app)
}

/// Fake Nitro's emoji picker: Phoenix is told you have Nitro.
pub fn patch_ready(v: &mut Value) -> bool {
    let Some(user) = v.pointer_mut("/d/user").and_then(Value::as_object_mut) else { return false };
    user.insert("premium_type".into(), json!(2));
    true
}

fn transform(app: &App, cfg: &Config, channel_id: Option<u64>, payload: &mut Value) -> bool {
    let mut changed = false;
    if let Some(content) = payload.get("content").and_then(Value::as_str) {
        if let Some(new) = transform_content(app, cfg, channel_id, content) {
            payload["content"] = Value::String(new);
            changed = true;
        }
    }
    if cfg.mods.no_reply_mention && payload["message_reference"].is_object() {
        match payload.get_mut("allowed_mentions").and_then(Value::as_object_mut) {
            Some(allowed) => {
                allowed.insert("replied_user".into(), json!(false));
            }
            None => {
                payload["allowed_mentions"] = json!({ "parse": ["users", "roles", "everyone"], "replied_user": false });
            }
        }
        changed = true;
        app.health.acted("reply-ping");
    }
    if cfg.mods.fake_nitro && !guilds::has_nitro(app) && stickers_as_images(app, channel_id, payload) {
        app.health.acted("fake-nitro");
        changed = true;
    }
    if cfg.mods.anonymise_files {
        for file in payload.get_mut("attachments").and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(name) = file["filename"].as_str() {
                file["filename"] = json!(anonymous_name(app, name));
                changed = true;
                app.health.acted("anonymise");
            }
        }
    }
    changed
}

/// The text of a message through every text mod. `None` when nothing changed.
fn transform_content(app: &App, cfg: &Config, channel_id: Option<u64>, content: &str) -> Option<String> {
    let mut text = content.to_string();
    if cfg.mods.tags {
        let tags = tag_list(cfg);
        if !tags.is_empty() {
            step(app, "tags", &mut text, |t| map_outside_code(t, |t| expand_tags(t, &tags)));
        }
    }
    if cfg.mods.text_replace && !cfg.text_replace.rules.is_empty() {
        let rules = compiled_rules(&cfg.text_replace.rules);
        step(app, "text-replace", &mut text, |t| map_outside_code(t, |t| apply_rules(t, &rules)));
    }
    if cfg.mods.send_timestamps {
        step(app, "timestamps", &mut text, |t| {
            map_outside_code(t, |t| timestamps(t, &cfg.timestamps.style, local_offset()))
        });
    }
    if cfg.mods.fake_nitro && !guilds::has_nitro(app) {
        let size = cfg.fake_nitro.emoji_size.clamp(16, 512);
        step(app, "fake-nitro", &mut text, |t| {
            map_outside_code(t, |t| {
                emojis_as_images(t, size, |id| {
                    channel_id.is_some_and(|c| guilds::usable_without_nitro(app, c, id, false))
                })
            })
        });
    }
    if cfg.clean_links.enabled {
        step(app, "links", &mut text, |t| clean_links::clean_text(t).into_owned());
    }
    if cfg.mods.unindent {
        step(app, "unindent", &mut text, unindent_code_blocks);
    }
    (text != content).then_some(text)
}

/// Runs one mod on the text, and notes when it changed something.
fn step(app: &App, id: &str, text: &mut String, f: impl FnOnce(&str) -> String) {
    let new = f(text);
    if new != *text {
        app.health.acted(id);
        *text = new;
    }
}

/// Applies `f` to the parts of `text` that are not code (```blocks``` and `inline`).
fn map_outside_code(text: &str, f: impl Fn(&str) -> String) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        // The first backtick starts either a block or inline code.
        let Some(start) = rest.find('`') else {
            out.push_str(&f(rest));
            return out;
        };
        let fence = if rest[start..].starts_with("```") { "```" } else { "`" };
        out.push_str(&f(&rest[..start]));
        let after = &rest[start + fence.len()..];
        match after.find(fence) {
            Some(end) => {
                let stop = start + fence.len() + end + fence.len();
                out.push_str(&rest[start..stop]);
                rest = &rest[stop..];
            }
            None => {
                // Unclosed: the rest is not code for Discord either.
                out.push_str(&rest[start..start + fence.len()]);
                rest = after;
            }
        }
    }
}

/// Removes the indentation shared by every line of each code block.
fn unindent_code_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let Some(end) = after.find("```") else { break };
        out.push_str(&rest[..start + 3]);
        let inner = &after[..end];
        // The first line holds the language (```rust).
        let (lang, code) = inner.split_once('\n').unwrap_or(("", inner));
        let indent = code
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.len() - l.trim_start_matches([' ', '\t']).len())
            .min()
            .unwrap_or(0);
        if indent > 0 && inner.contains('\n') {
            out.push_str(lang);
            out.push('\n');
            let lines: Vec<&str> =
                code.split('\n').map(|l| if l.len() >= indent { &l[indent..] } else { l.trim_start() }).collect();
            out.push_str(&lines.join("\n"));
        } else {
            out.push_str(inner);
        }
        out.push_str("```");
        rest = &after[end + 3..];
    }
    out.push_str(rest);
    out
}

/// Tags saved in the settings: `name: text`.
pub fn tag_list(cfg: &Config) -> Vec<(String, String)> {
    cfg.tags
        .tags
        .iter()
        .filter_map(|line| {
            let (name, text) = line.split_once(':')?;
            let name = name.trim().trim_start_matches(";;").to_ascii_lowercase();
            (!name.is_empty()).then(|| (name, text.trim().replace("\\n", "\n")))
        })
        .collect()
}

static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r";;([\w-]+)").unwrap());

fn expand_tags(text: &str, tags: &[(String, String)]) -> String {
    TAG.replace_all(text, |c: &regex::Captures| {
        let name = c[1].to_ascii_lowercase();
        tags.iter().find(|(n, _)| *n == name).map(|(_, t)| t.clone()).unwrap_or_else(|| c[0].to_string())
    })
    .into_owned()
}

enum Rule {
    Plain(String, String),
    Regex(Regex, String),
}

/// Rules from the settings, compiled once for as long as they don't change.
type CompiledRules = (Vec<String>, std::sync::Arc<Vec<Rule>>);
static RULES_CACHE: Mutex<Option<CompiledRules>> = Mutex::new(None);

/// After a crash (safe mode): a lock the crashed code held works again.
pub fn clear_poison() {
    RULES_CACHE.clear_poison();
}

fn compiled_rules(lines: &[String]) -> std::sync::Arc<Vec<Rule>> {
    let mut cache = RULES_CACHE.lock().unwrap();
    if let Some((key, rules)) = cache.as_ref() {
        if key == lines {
            return rules.clone();
        }
    }
    let rules: Vec<Rule> = lines
        .iter()
        .filter_map(|line| {
            let (find, replace) = line.split_once("=>")?;
            let (find, replace) = (find.trim(), replace.trim().replace("\\n", "\n"));
            if find.len() > 2 && find.starts_with('/') && find.ends_with('/') {
                Regex::new(&find[1..find.len() - 1]).ok().map(|re| Rule::Regex(re, replace))
            } else if !find.is_empty() {
                Some(Rule::Plain(find.to_string(), replace))
            } else {
                None
            }
        })
        .collect();
    let rules = std::sync::Arc::new(rules);
    *cache = Some((lines.to_vec(), rules.clone()));
    rules
}

fn apply_rules(text: &str, rules: &[Rule]) -> String {
    let mut out = text.to_string();
    for rule in rules {
        out = match rule {
            Rule::Plain(find, replace) => out.replace(find.as_str(), replace),
            Rule::Regex(re, replace) => re.replace_all(&out, replace.as_str()).into_owned(),
        };
    }
    out
}

fn local_offset() -> time::UtcOffset {
    time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC)
}

static CLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\[(?:(\d{4})-(\d{1,2})-(\d{1,2})[ T]|(\d{1,2})/(\d{1,2})(?:/(\d{4}))? )?(\d{1,2})(?::(\d{2})|h(\d{2})?)\]",
    )
    .unwrap()
});
static RELATIVE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\[(?:in |dans |\+)\s*(\d{1,4})\s*(s|sec|secs|m|min|mins|h|hr|hrs|d|j|days?|jours?)\]").unwrap()
});

/// `[18:30]`, `[18h30]`, `[18h]`, `[24/12 18:30]`, `[2026-12-24 18:30]` and
/// `[in 2h]` become Discord timestamps (`<t:…:t>`), shown in everyone's own
/// time zone.
fn timestamps(text: &str, style: &str, offset: time::UtcOffset) -> String {
    use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time};
    let forced = ["t", "T", "d", "D", "f", "F", "R"].contains(&style).then_some(style);
    let now = OffsetDateTime::now_utc().to_offset(offset);
    let text = CLOCK.replace_all(text, |c: &regex::Captures| {
        let num = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<i32>().ok());
        let (year, month, day, dated) = match (num(1), num(4)) {
            (Some(y), _) => (y, num(2).unwrap_or(1), num(3).unwrap_or(1), true),
            (None, Some(d)) => (num(6).unwrap_or(now.year()), num(5).unwrap_or(1), d, true),
            _ => (now.year(), now.month() as i32, now.day() as i32, false),
        };
        let minute = num(8).or(num(9)).unwrap_or(0);
        let parsed = Month::try_from(month as u8)
            .ok()
            .and_then(|m| Date::from_calendar_date(year, m, day as u8).ok())
            .zip(Time::from_hms(num(7).unwrap_or(0) as u8, minute as u8, 0).ok());
        match parsed {
            Some((date, time)) => {
                let ts = PrimitiveDateTime::new(date, time).assume_offset(offset).unix_timestamp();
                format!("<t:{ts}:{}>", forced.unwrap_or(if dated { "f" } else { "t" }))
            }
            None => c[0].to_string(),
        }
    });
    RELATIVE
        .replace_all(&text, |c: &regex::Captures| {
            let n: i64 = c[1].parse().unwrap_or(0);
            let unit = c[2].to_ascii_lowercase();
            let secs = match unit.chars().next() {
                Some('s') => n,
                Some('m') => n * 60,
                Some('h') => n * 3600,
                _ => n * 86_400,
            };
            format!("<t:{}:{}>", now.unix_timestamp() + secs, forced.unwrap_or("R"))
        })
        .into_owned()
}

static EMOJI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<(a?):(\w{2,32}):(\d{15,21})>").unwrap());

/// Custom emojis you cannot use become images (links Discord shows as images).
fn emojis_as_images(text: &str, size: u32, usable: impl Fn(u64) -> bool) -> String {
    EMOJI
        .replace_all(text, |c: &regex::Captures| {
            let id: u64 = c[3].parse().unwrap_or_default();
            if usable(id) {
                return c[0].to_string();
            }
            let ext = if &c[1] == "a" { "gif" } else { "webp" };
            format!(
                "[:{}:](https://cdn.discordapp.com/emojis/{id}.{ext}?size={size}&name={}&quality=lossless)",
                &c[2], &c[2]
            )
        })
        .into_owned()
}

/// Stickers you cannot use are replaced by their image.
fn stickers_as_images(app: &App, channel_id: Option<u64>, payload: &mut Value) -> bool {
    let Some(ids) = payload["sticker_ids"].as_array().cloned() else { return false };
    let mut kept = Vec::new();
    let mut links = Vec::new();
    for id in ids {
        let Some(n) = crate::util::snowflake(&id) else { continue };
        if channel_id.is_some_and(|c| guilds::usable_without_nitro(app, c, n, true)) {
            kept.push(id);
        } else {
            links.push(format!("https://media.discordapp.net/stickers/{n}.webp?size=160"));
        }
    }
    if links.is_empty() {
        return false;
    }
    payload["sticker_ids"] = Value::Array(kept);
    let content = payload["content"].as_str().unwrap_or_default();
    let joined = links.join("\n");
    payload["content"] = json!(if content.is_empty() { joined } else { format!("{content}\n{joined}") });
    true
}

/// A file name that tells nothing, with the same extension (`IMG_2041.jpg` → `3fa8c01d2e.jpg`).
fn anonymous_name(app: &App, original: &str) -> String {
    let ext = original
        .rsplit_once('.')
        .map(|(_, e)| e)
        .filter(|e| !e.is_empty() && e.len() <= 10 && e.chars().all(|c| c.is_ascii_alphanumeric()));
    let mut h = sha1_smol::Sha1::new();
    h.update(app.control_token.as_bytes());
    h.update(original.as_bytes());
    let base: String = h.digest().to_string().chars().take(10).collect();
    match ext {
        Some(ext) => format!("{base}.{ext}"),
        None => base,
    }
}

/// One part of a multipart body.
struct Part {
    head: String,
    data: Vec<u8>,
}

fn boundary(content_type: &str) -> Option<String> {
    let b = content_type.split(';').find_map(|p| p.trim().strip_prefix("boundary="))?;
    Some(b.trim_matches('"').to_string())
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > hay.len() {
        return None;
    }
    hay[from..].windows(needle.len()).position(|w| w == needle).map(|i| i + from)
}

fn parse_multipart(body: &[u8], boundary: &str) -> Option<Vec<Part>> {
    let delim = format!("--{boundary}").into_bytes();
    let mut next_delim = b"\r\n".to_vec();
    next_delim.extend_from_slice(&delim);
    let mut pos = find(body, &delim, 0)? + delim.len();
    let mut parts = Vec::new();
    loop {
        if body[pos..].starts_with(b"--") {
            return Some(parts);
        }
        if body[pos..].starts_with(b"\r\n") {
            pos += 2;
        }
        let head_end = find(body, b"\r\n\r\n", pos)?;
        let head = String::from_utf8_lossy(&body[pos..head_end]).into_owned();
        let data_start = head_end + 4;
        let end = find(body, &next_delim, data_start)?;
        parts.push(Part { head, data: body[data_start..end].to_vec() });
        pos = end + next_delim.len();
    }
}

fn build_multipart(parts: &[Part], boundary: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(format!("--{boundary}\r\n{}\r\n\r\n", part.head).as_bytes());
        out.extend_from_slice(&part.data);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}

static FILENAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"filename="([^"]*)""#).unwrap());

fn rewrite_multipart(
    app: &App,
    cfg: &Config,
    channel_id: Option<u64>,
    content_type: &str,
    body: &[u8],
) -> Option<Vec<u8>> {
    let boundary = boundary(content_type)?;
    let mut parts = parse_multipart(body, &boundary)?;
    let mut changed = false;
    for part in &mut parts {
        if part.head.contains("name=\"payload_json\"") {
            let mut payload: Value = serde_json::from_slice(&part.data).ok()?;
            if transform(app, cfg, channel_id, &mut payload) {
                part.data = serde_json::to_vec(&payload).ok()?;
                changed = true;
            }
        } else if cfg.mods.anonymise_files && FILENAME.is_match(&part.head) {
            part.head = FILENAME
                .replace(&part.head, |c: &regex::Captures| format!("filename=\"{}\"", anonymous_name(app, &c[1])))
                .into_owned();
            changed = true;
        }
    }
    changed.then(|| build_multipart(&parts, &boundary))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{self, Mod};

    fn json_headers() -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        h
    }

    fn send(app: &App, body: &str) -> Value {
        serde_json::from_slice(&rewrite(app, &json_headers(), Bytes::from(body.to_string()), Some(1))).unwrap()
    }

    #[test]
    fn cleans_links_of_sent_messages() {
        let app = App::for_tests();
        let out = send(&app, r#"{"content":"https://youtu.be/a?si=b","nonce":"1"}"#);
        assert_eq!(out["content"], "https://youtu.be/a");
        assert_eq!(out["nonce"], "1");
    }

    #[test]
    fn leaves_messages_alone_when_off_or_unchanged() {
        let app = App::for_tests();
        let plain = Bytes::from(r#"{"content":"hello"}"#);
        assert_eq!(rewrite(&app, &json_headers(), plain.clone(), None), plain);
        settings::set_mod(&app, Mod::find("links").unwrap(), false);
        let tracked = Bytes::from(r#"{"content":"https://youtu.be/a?si=b"}"#);
        assert_eq!(rewrite(&app, &json_headers(), tracked.clone(), None), tracked);
        // Neither JSON nor multipart: untouched.
        settings::set_mod(&app, Mod::find("links").unwrap(), true);
        assert_eq!(rewrite(&app, &HeaderMap::new(), tracked.clone(), None), tracked);
    }

    #[test]
    fn code_is_left_alone() {
        let upper = |t: &str| t.to_uppercase();
        assert_eq!(map_outside_code("a `b` c ```d``` e", upper), "A `b` C ```d``` E");
        assert_eq!(map_outside_code("a `b", upper), "A `B");
    }

    #[test]
    fn unindents_code_blocks() {
        let text = "look:\n```rust\n    fn a() {\n        b();\n    }\n```\nok";
        assert_eq!(unindent_code_blocks(text), "look:\n```rust\nfn a() {\n    b();\n}\n```\nok");
        assert_eq!(unindent_code_blocks("```x```"), "```x```");
    }

    #[test]
    fn expands_tags_and_rules() {
        let app = App::for_tests();
        app.update_cfg(|c| {
            c.tags.tags = vec!["hi: Hello there!".into(), ";;sig: -- sent with cinder".into()];
            c.text_replace.rules = vec!["teh => the".into(), r"/\bu\b/ => you".into()];
        });
        let out = send(&app, r#"{"content":";;HI teh cat, u ok? ;;sig `;;hi`"}"#);
        assert_eq!(out["content"], "Hello there! the cat, you ok? -- sent with cinder `;;hi`");
    }

    #[test]
    fn makes_timestamps() {
        let utc = time::UtcOffset::UTC;
        assert_eq!(timestamps("[2026-12-24 18:30]", "auto", utc), "<t:1798137000:f>");
        assert_eq!(timestamps("at [24/12/2026 18h30]", "auto", utc), "at <t:1798137000:f>");
        assert_eq!(timestamps("[2026-12-24 18h]", "F", utc), "<t:1798135200:F>");
        assert!(timestamps("[18:30]", "auto", utc).ends_with(":t>"));
        assert!(timestamps("[in 2h]", "auto", utc).ends_with(":R>"));
        assert_eq!(timestamps("[25:99] [1:2]", "auto", utc), "[25:99] [1:2]");
    }

    #[test]
    fn reply_without_mention() {
        let app = App::for_tests();
        app.update_cfg(|c| c.mods.no_reply_mention = true);
        let out = send(&app, r#"{"content":"ok","message_reference":{"message_id":"5"}}"#);
        assert_eq!(out["allowed_mentions"]["replied_user"], false);
        let out = send(
            &app,
            r#"{"content":"ok","message_reference":{"message_id":"5"},"allowed_mentions":{"parse":[],"replied_user":true}}"#,
        );
        assert_eq!(out["allowed_mentions"], json!({ "parse": [], "replied_user": false }));
    }

    #[test]
    fn emojis_and_stickers_without_nitro() {
        let text = emojis_as_images("hi <:blob:123456789012345678> <a:dance:223456789012345678>", 48, |id| id == 1);
        assert_eq!(
            text,
            "hi [:blob:](https://cdn.discordapp.com/emojis/123456789012345678.webp?size=48&name=blob&quality=lossless) \
             [:dance:](https://cdn.discordapp.com/emojis/223456789012345678.gif?size=48&name=dance&quality=lossless)"
        );
        let app = App::for_tests();
        app.update_cfg(|c| c.mods.fake_nitro = true);
        let out = send(&app, r#"{"content":"","sticker_ids":["999"]}"#);
        assert_eq!(out["sticker_ids"], json!([]));
        assert_eq!(out["content"], "https://media.discordapp.net/stickers/999.webp?size=160");
    }

    #[test]
    fn anonymises_file_names_everywhere() {
        let app = App::for_tests();
        app.update_cfg(|c| c.mods.anonymise_files = true);
        let out = send(
            &app,
            r#"{"content":"","attachments":[{"id":"0","filename":"IMG_2041.JPG","uploaded_filename":"x"}]}"#,
        );
        let name = out["attachments"][0]["filename"].as_str().unwrap();
        assert!(name.ends_with(".JPG") && !name.contains("IMG"), "{name}");
        let slots = rewrite_upload_slots(&app, Bytes::from(r#"{"files":[{"filename":"IMG_2041.JPG","id":"0"}]}"#), 1);
        let slots: Value = serde_json::from_slice(&slots).unwrap();
        assert_eq!(slots["files"][0]["filename"], name);
    }

    #[test]
    fn rewrites_multipart_messages() {
        let app = App::for_tests();
        app.update_cfg(|c| c.mods.anonymise_files = true);
        let body = "--B\r\nContent-Disposition: form-data; name=\"payload_json\"\r\n\r\n{\"content\":\"https://youtu.be/a?si=b\"}\r\n\
                    --B\r\nContent-Disposition: form-data; name=\"files[0]\"; filename=\"secret.png\"\r\nContent-Type: image/png\r\n\r\n\x01\x02\r\n--B--\r\n";
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_TYPE, "multipart/form-data; boundary=B".parse().unwrap());
        let out = rewrite(&app, &headers, Bytes::from(body.to_string()), Some(1));
        let parts = parse_multipart(&out, "B").unwrap();
        assert_eq!(parts.len(), 2);
        let payload: Value = serde_json::from_slice(&parts[0].data).unwrap();
        assert_eq!(payload["content"], "https://youtu.be/a");
        assert!(!parts[1].head.contains("secret") && parts[1].head.contains(".png\""));
        assert_eq!(parts[1].data, b"\x01\x02");
    }
}
