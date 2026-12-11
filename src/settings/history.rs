//! The deleted and edited messages cinder kept, for the settings page: search,
//! filter, pages, and export to a file (JSON, CSV or a readable HTML page).
//! Everything stays on this computer: an export is a download the user asks for.

use std::collections::HashMap;
use std::fmt::Write as _;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::state::App;
use crate::store::{Find, Kind, Stored};

/// Messages per page on the settings page.
const PAGE: usize = 50;
/// At most this many messages in one export.
const MAX_EXPORT: usize = 100_000;

/// What the page asks: text to find, kind, and where the page starts.
pub struct Query {
    pub text: String,
    pub kind: Kind,
    pub before: Option<u64>,
}

impl Query {
    pub fn from_params(params: &HashMap<String, String>) -> Self {
        let text = params.get("q").map(|v| crate::util::percent_decode(&v.replace('+', " "))).unwrap_or_default();
        let kind = match params.get("kind").map(String::as_str) {
            Some("deleted") => Kind::Deleted,
            Some("edited") => Kind::Edited,
            _ => Kind::All,
        };
        let before = params.get("before").and_then(|b| b.parse().ok());
        Query { text: text.trim().to_string(), kind, before }
    }
}

/// When a message was sent, from its id (seconds since 1970).
fn sent_at(id: u64) -> u64 {
    ((id >> 22) + 1_420_070_400_000) / 1000
}

/// One kept message, as the page and the exports show it.
fn item(app: &App, m: &Stored, edited: bool) -> Value {
    let author = &m.json["author"];
    let place = crate::plugins::guilds::describe_channel(app, m.channel_id)
        .map(|(c, g)| format!("#{c} · {g}"))
        .or_else(|| {
            let s = app.session.lock().unwrap();
            s.group_dms.get(&m.channel_id).map(|g| g.name.clone().unwrap_or_else(|| "Group".into()))
        })
        .unwrap_or_else(|| "Direct message".into());
    json!({
        "id": m.id.to_string(),
        "channel_id": m.channel_id.to_string(),
        "guild_id": crate::plugins::guilds::guild_id(app, m.channel_id).map(|g| g.to_string()),
        "place": place,
        "author": author["global_name"].as_str().or_else(|| author["username"].as_str()).unwrap_or("?"),
        "author_id": author["id"].as_str().unwrap_or_default(),
        "content": m.content,
        "previous": app.store.history(m.id).unwrap_or_default(),
        "deleted": m.deleted,
        "edited": edited,
        "time": sent_at(m.id),
    })
}

/// One page of kept messages, newest first.
pub fn page(app: &App, q: &Query) -> Result<Value> {
    let found = app.store.find(&Find { query: &q.text, kind: q.kind, before: q.before, limit: PAGE + 1 })?;
    let more = found.len() > PAGE;
    let items: Vec<Value> = found.iter().take(PAGE).map(|(m, edited)| item(app, m, *edited)).collect();
    let next = if more { found.get(PAGE - 1).map(|(m, _)| m.id.to_string()) } else { None };
    Ok(json!({ "items": items, "more": more, "next": next }))
}

/// Every kept message matching `q` (its page start is ignored).
fn all(app: &App, q: &Query) -> Result<Vec<Value>> {
    let mut items = Vec::new();
    let mut before = None;
    loop {
        let found = app.store.find(&Find { query: &q.text, kind: q.kind, before, limit: 1000 })?;
        let Some((last, _)) = found.last() else { break };
        before = Some(last.id);
        let full = found.len() == 1000;
        items.extend(found.iter().map(|(m, edited)| item(app, m, *edited)));
        if !full || items.len() >= MAX_EXPORT {
            break;
        }
    }
    items.truncate(MAX_EXPORT);
    Ok(items)
}

fn time_text(secs: u64) -> String {
    time::OffsetDateTime::from_unix_timestamp(secs as i64)
        .ok()
        .and_then(|t| t.format(&time::format_description::well_known::Rfc3339).ok())
        .unwrap_or_default()
}

fn status(item: &Value) -> &'static str {
    match (item["deleted"].as_bool() == Some(true), item["edited"].as_bool() == Some(true)) {
        (true, true) => "edited, then deleted",
        (true, false) => "deleted",
        _ => "edited",
    }
}

/// A CSV cell: quoted, and never read as a formula by spreadsheets.
fn csv_cell(text: &str) -> String {
    let text = if text.starts_with(['=', '+', '-', '@', '\t', '\r']) { format!("'{text}") } else { text.to_string() };
    format!("\"{}\"", text.replace('"', "\"\""))
}

fn html_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn csv(items: &[Value]) -> String {
    let mut out = String::from("time,place,author,author_id,status,content,earlier versions,link\r\n");
    for i in items {
        let previous: Vec<&str> = i["previous"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let link = link(i);
        let cells = [
            time_text(i["time"].as_u64().unwrap_or_default()),
            i["place"].as_str().unwrap_or_default().to_string(),
            i["author"].as_str().unwrap_or_default().to_string(),
            i["author_id"].as_str().unwrap_or_default().to_string(),
            status(i).to_string(),
            i["content"].as_str().unwrap_or_default().to_string(),
            previous.join(" | "),
            link,
        ];
        let row: Vec<String> = cells.iter().map(|c| csv_cell(c)).collect();
        out.push_str(&row.join(","));
        out.push_str("\r\n");
    }
    out
}

fn link(item: &Value) -> String {
    format!(
        "https://discord.com/channels/{}/{}/{}",
        item["guild_id"].as_str().unwrap_or("@me"),
        item["channel_id"].as_str().unwrap_or_default(),
        item["id"].as_str().unwrap_or_default()
    )
}

fn html(items: &[Value]) -> String {
    let mut out = String::from(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><title>Messages kept by cinder</title>\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n<style>\n\
         body{margin:0;background:#1e1f22;color:#f2f3f5;font:15px/1.45 system-ui,sans-serif}\n\
         main{max-width:760px;margin:0 auto;padding:28px 18px}\nh1{font-size:20px}\n\
         .m{border-top:1px solid #3f4147;padding:10px 0}\n.meta{color:#80848e;font-size:12px}\n\
         .meta b{color:#b5bac1}\n.text{white-space:pre-wrap;word-break:break-word}\n.del{color:#ff8a8d}\n\
         .old{color:#80848e;font-size:13px;white-space:pre-wrap}\na{color:#ff9a5c}\n</style></head><body><main>\n",
    );
    let _ = writeln!(
        out,
        "<h1>Messages kept by cinder</h1><p class=\"meta\">{} message(s), newest first.</p>",
        items.len()
    );
    for i in items {
        let deleted = i["deleted"].as_bool() == Some(true);
        let _ = write!(
            out,
            "<div class=\"m\"><div class=\"meta\"><b>{}</b> · {} · {} · {} · <a href=\"{}\">open</a></div>\
             <div class=\"text{}\">{}</div>",
            html_escape(i["author"].as_str().unwrap_or_default()),
            html_escape(i["place"].as_str().unwrap_or_default()),
            time_text(i["time"].as_u64().unwrap_or_default()),
            status(i),
            html_escape(&link(i)),
            if deleted { " del" } else { "" },
            html_escape(i["content"].as_str().filter(|c| !c.is_empty()).unwrap_or("(no text)")),
        );
        for old in i["previous"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let _ = write!(out, "<div class=\"old\">↳ {}</div>", html_escape(old));
        }
        out.push_str("</div>\n");
    }
    out.push_str("</main></body></html>\n");
    out
}

/// The kept messages matching `q` as a file: (content type, file name, content).
pub fn export(app: &App, q: &Query, format: &str) -> Result<(&'static str, String, Vec<u8>)> {
    let items = all(app, q)?;
    let now =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or_default();
    let date = time_text(now).get(..10).unwrap_or("export").to_string();
    Ok(match format {
        "json" => ("application/json", format!("cinder-messages-{date}.json"), serde_json::to_vec_pretty(&items)?),
        "csv" => ("text/csv; charset=utf-8", format!("cinder-messages-{date}.csv"), {
            // A BOM so that spreadsheets read the accents right.
            let mut bytes = b"\xEF\xBB\xBF".to_vec();
            bytes.extend(csv(&items).into_bytes());
            bytes
        }),
        "html" => ("text/html; charset=utf-8", format!("cinder-messages-{date}.html"), html(&items).into_bytes()),
        _ => bail!("unknown format"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keep(app: &App, id: u64, content: &str, deleted: bool) {
        let msg = json!({
            "id": id.to_string(), "channel_id": "10", "content": content,
            "author": { "id": "5", "username": "friend", "global_name": "Friend" },
        });
        app.store.observe(&msg).unwrap();
        if deleted {
            app.store.mark_deleted(id).unwrap();
        } else {
            let mut edit = msg.clone();
            edit["content"] = json!(format!("{content} (edited)"));
            app.store.observe(&edit).unwrap();
        }
    }

    fn params(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn pages_filters_and_search() {
        let app = App::for_tests();
        let base = 1_300_000_000_000_000_000u64;
        for i in 0..60 {
            keep(&app, base + i, &format!("message {i}"), i % 2 == 0);
        }
        let first = page(&app, &Query::from_params(&params(&[]))).unwrap();
        assert_eq!(first["items"].as_array().unwrap().len(), PAGE);
        assert_eq!(first["more"], true);
        let next = first["next"].as_str().unwrap().to_string();
        let second = page(&app, &Query::from_params(&params(&[("before", &next)]))).unwrap();
        assert_eq!(second["items"].as_array().unwrap().len(), 10);
        assert_eq!(second["more"], false);

        let deleted = page(&app, &Query::from_params(&params(&[("kind", "deleted")]))).unwrap();
        assert!(deleted["items"].as_array().unwrap().iter().all(|m| m["deleted"] == true));
        let edited = page(&app, &Query::from_params(&params(&[("kind", "edited")]))).unwrap();
        assert!(edited["items"].as_array().unwrap().iter().all(|m| m["edited"] == true && m["deleted"] == false));
        let found = page(&app, &Query::from_params(&params(&[("q", "message+59")]))).unwrap();
        assert_eq!(found["items"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn exports_every_format_safely() {
        let app = App::for_tests();
        keep(&app, 1_300_000_000_000_000_001, "=HYPERLINK(\"x\") <b>bold</b> \"quoted\"", true);
        keep(&app, 1_300_000_000_000_000_002, "éàü", false);
        let q = Query::from_params(&HashMap::new());

        let (_, name, json_bytes) = export(&app, &q, "json").unwrap();
        assert!(name.ends_with(".json"));
        let items: Vec<Value> = serde_json::from_slice(&json_bytes).unwrap();
        assert_eq!(items.len(), 2);

        let (_, _, csv_bytes) = export(&app, &q, "csv").unwrap();
        let csv = String::from_utf8(csv_bytes).unwrap();
        assert!(csv.contains("\"'=HYPERLINK(\"\"x\"\")"), "formulas are neutralised: {csv}");
        assert!(csv.contains("éàü (edited)"));

        let (_, _, html_bytes) = export(&app, &q, "html").unwrap();
        let html = String::from_utf8(html_bytes).unwrap();
        assert!(html.contains("&lt;b&gt;bold&lt;/b&gt;") && !html.contains("<b>bold</b>"));

        assert!(export(&app, &q, "exe").is_err());
    }
}
