use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

/// Lit un snowflake Discord (chaîne ou nombre JSON).
pub fn snowflake(v: &Value) -> Option<u64> {
    match v {
        Value::String(s) => s.parse().ok(),
        Value::Number(n) => n.as_u64(),
        _ => None,
    }
}

pub fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

/// Paramètres d'une query string (sans décodage, suffisant pour les ids et les noms simples).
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

/// Décode un segment d'URL (`%F0%9F%97%91` → 🗑).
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

/// Structure d'une valeur JSON (noms des champs et types, jamais les valeurs).
pub fn shape(v: &Value, depth: usize) -> String {
    match v {
        Value::Object(m) if depth > 0 => format!(
            "{{{}}}",
            m.iter()
                .map(|(k, v)| format!("{k}: {}", shape(v, depth - 1)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        Value::Object(m) => format!("{{{} champ(s)}}", m.len()),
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

/// Met un texte sur une seule ligne et le coupe à `max` caractères.
pub fn one_line(text: &str, max: usize) -> String {
    let flat = text
        .replace("\r\n", "\n")
        .replace('\n', " ↵ ")
        .replace("```", "ˋˋˋ");
    let flat = flat.trim();
    if flat.is_empty() {
        return "(vide)".to_string();
    }
    if flat.chars().count() <= max {
        return flat.to_string();
    }
    let mut cut: String = flat.chars().take(max).collect();
    cut.push('…');
    cut
}
