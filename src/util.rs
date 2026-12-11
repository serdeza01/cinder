use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// Reads a Discord snowflake (JSON string or number).
pub fn snowflake(v: &Value) -> Option<u64> {
    match v {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_u64(),
        _ => None,
    }
}

pub fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or_default()
}

/// Query string parameters (no decoding, enough for ids and simple names).
pub fn query_params(query: Option<&str>) -> HashMap<String, String> {
    query
        .unwrap_or("")
        .split('&')
        .filter(|kv| !kv.is_empty())
        .map(|kv| match kv.split_once('=') {
            Some((k, v)) => (k.to_string(), v.to_string()),
            None => (kv.to_string(), String::new()),
        })
        .collect()
}

/// Decodes a URL segment (`%F0%9F%97%91` → 🗑).
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Shape of a JSON value (field names and types, never the values).
pub fn shape(v: &Value, depth: usize) -> String {
    match v {
        Value::Object(m) if depth > 0 => format!(
            "{{{}}}",
            m.iter().map(|(k, v)| format!("{k}: {}", shape(v, depth - 1))).collect::<Vec<_>>().join(", ")
        ),
        Value::Object(m) => format!("{{{} field(s)}}", m.len()),
        Value::Array(a) => match a.first() {
            Some(first) if depth > 0 => format!("[{} × {}]", a.len(), shape(first, depth - 1)),
            _ => format!("[{}]", a.len()),
        },
        Value::String(_) => "str".into(),
        Value::Number(_) => "num".into(),
        Value::Bool(_) => "bool".into(),
        Value::Null => "null".into(),
    }
}

/// Puts a text on a single line and cuts it at `max` characters.
pub fn one_line(text: &str, max: usize) -> String {
    let flat = text.replace("\r\n", "\n").replace('\n', " ↵ ").replace("```", "ˋˋˋ");
    let flat = flat.trim();
    if flat.is_empty() {
        return "(empty)".to_string();
    }
    if flat.chars().count() <= max {
        return flat.to_string();
    }
    let mut cut: String = flat.chars().take(max).collect();
    cut.push('…');
    cut
}

/// A command that does not open a console window (cinder is a tray app).
#[cfg(windows)]
pub fn hidden_command(program: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let mut cmd = std::process::Command::new(program);
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd
}

/// Encodes a value for a URL query (`a b&c` → `a%20b%26c`).
pub fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Opens an address in the default browser.
pub fn open_url(url: &str) {
    #[cfg(windows)]
    let result = hidden_command("rundll32").args(["url.dll,FileProtocolHandler", url]).spawn();
    #[cfg(not(windows))]
    let result = std::process::Command::new("open").arg(url).spawn();
    if let Err(e) = result {
        tracing::warn!("cannot open the browser: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_percent_escapes() {
        assert_eq!(percent_decode("%F0%9F%97%91%EF%B8%8F"), "🗑️");
        assert_eq!(percent_decode("abc%2"), "abc%2");
        assert_eq!(percent_decode("%zz"), "%zz");
    }
}
