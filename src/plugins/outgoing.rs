//! Messages you send or edit, on their way to Discord.

use bytes::Bytes;
use hyper::header::{self, HeaderMap};
use serde_json::Value;

use crate::plugins::clean_links;
use crate::state::App;

/// The JSON body of a message being sent or edited, changed by the mods that
/// act on outgoing messages. Returned unchanged when no mod changes it.
pub fn rewrite(app: &App, headers: &HeaderMap, body: Bytes) -> Bytes {
    let cfg = app.cfg();
    if !cfg.clean_links.enabled {
        return body;
    }
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("application/json"));
    if !is_json {
        return body;
    }
    let Ok(mut payload) = serde_json::from_slice::<Value>(&body) else { return body };
    let mut changed = false;
    if let Some(content) = payload.get("content").and_then(Value::as_str) {
        if let std::borrow::Cow::Owned(clean) = clean_links::clean_text(content) {
            payload["content"] = Value::String(clean);
            changed = true;
        }
    }
    if !changed {
        return body;
    }
    serde_json::to_vec(&payload).map(Bytes::from).unwrap_or(body)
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

    #[test]
    fn cleans_links_of_sent_messages() {
        let app = App::for_tests();
        let body = Bytes::from(r#"{"content":"https://youtu.be/a?si=b","nonce":"1"}"#);
        let out: Value = serde_json::from_slice(&rewrite(&app, &json_headers(), body)).unwrap();
        assert_eq!(out["content"], "https://youtu.be/a");
        assert_eq!(out["nonce"], "1");
    }

    #[test]
    fn leaves_messages_alone_when_off_or_unchanged() {
        let app = App::for_tests();
        let plain = Bytes::from(r#"{"content":"hello"}"#);
        assert_eq!(rewrite(&app, &json_headers(), plain.clone()), plain);
        settings::set_mod(&app, Mod::find("links").unwrap(), false);
        let tracked = Bytes::from(r#"{"content":"https://youtu.be/a?si=b"}"#);
        assert_eq!(rewrite(&app, &json_headers(), tracked.clone()), tracked);
        // Not JSON (files sent directly): untouched.
        settings::set_mod(&app, Mod::find("links").unwrap(), true);
        assert_eq!(rewrite(&app, &HeaderMap::new(), tracked.clone()), tracked);
    }
}
