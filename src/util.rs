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
