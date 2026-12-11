//! Calls to Discord's API on your behalf, for mods that need something
//! Phoenix did not ask for (a friend invite link, a linked message, marking
//! everything as read…).
//!
//! cinder uses the headers of Phoenix's own last request (token included):
//! they stay in memory and are only sent to the same Discord host
//! (`discord.com`, `ptb.discord.com` or `canary.discord.com`).

use std::sync::Mutex;

use anyhow::{bail, Context, Result};
use http::header::{self, HeaderMap, HeaderName};
use http::Method;
use serde_json::Value;

use crate::state::App;

/// Headers copied from Phoenix's requests.
const COPIED: [&str; 6] =
    ["authorization", "user-agent", "x-super-properties", "x-discord-locale", "x-discord-timezone", "accept-language"];

#[derive(Default)]
pub struct Auth {
    inner: Mutex<Option<(String, HeaderMap)>>,
}

impl Auth {
    /// After a crash (safe mode): the lock works again.
    pub fn clear_poison(&self) {
        self.inner.clear_poison();
    }

    /// Keeps the headers of an authenticated request Phoenix made to `host`.
    pub fn remember(&self, host: &str, headers: &HeaderMap) {
        if !headers.contains_key(header::AUTHORIZATION) {
            return;
        }
        let mut copied = HeaderMap::new();
        for name in COPIED {
            if let Some(v) = headers.get(name) {
                copied.insert(HeaderName::from_static(name), v.clone());
            }
        }
        *self.inner.lock().unwrap() = Some((host.to_string(), copied));
    }

    fn get(&self) -> Option<(String, HeaderMap)> {
        self.inner.lock().unwrap().clone()
    }
}

/// Sends a request to Discord's API (`path` starts after `/api/v9`) and
/// returns the JSON answer (`null` for an empty one).
pub async fn call(app: &App, method: Method, path: &str, body: Option<&Value>) -> Result<Value> {
    let (host, headers) = app.api_auth.get().context("Discord has not been used through cinder yet")?;
    let mut req = app.http.request(method, format!("https://{host}/api/v9{path}")).headers(headers);
    if let Some(body) = body {
        req = req.header(header::CONTENT_TYPE, "application/json").body(serde_json::to_vec(body)?);
    }
    let resp = req.send().await.context("cannot reach Discord")?;
    let status = resp.status();
    let bytes = resp.bytes().await?;
    if !status.is_success() {
        let message = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|v| v["message"].as_str().map(str::to_string))
            .unwrap_or_default();
        bail!("Discord answered {status} {message}");
    }
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_slice(&bytes)?)
}
