//! Gateway WebSocket relay between Phoenix and Discord.
//!
//! Phoenix ↔ (WebSocket server) cinder (WebSocket client) ↔ gateway.discord.gg
//!
//! The Discord → Phoenix direction is decompressed, passed to the plugins and
//! compressed again with the same algorithm. The Phoenix → Discord direction
//! is relayed as is.

use std::sync::atomic::Ordering;
use std::sync::Arc;

use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use http::header::{self, HeaderName};
use http::{Request, Response, StatusCode};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::handshake::derive_accept_key;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;
use tracing::{info, warn};

use crate::codec::{Compression, Deflater, Inflater};
use crate::http_hooks::{empty, Body};
use crate::plugins;
use crate::state::App;
use crate::util::query_params;

pub fn is_upgrade(req: &Request<Incoming>) -> bool {
    req.headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

// `WebSocketConfig` is `#[non_exhaustive]` in recent tungstenite versions.
#[allow(clippy::field_reassign_with_default)]
fn ws_config() -> WebSocketConfig {
    let mut cfg = WebSocketConfig::default();
    cfg.max_message_size = Some(512 << 20);
    cfg.max_frame_size = Some(128 << 20);
    cfg
}

/// Client headers copied to Discord (no extension or subprotocol is negotiated).
fn forward_header(name: &HeaderName) -> bool {
    !matches!(
        name.as_str(),
        "host"
            | "connection"
            | "upgrade"
            | "content-length"
            | "sec-websocket-key"
            | "sec-websocket-version"
            | "sec-websocket-extensions"
            | "sec-websocket-protocol"
            | "sec-websocket-accept"
            | "proxy-connection"
            | "proxy-authorization"
    )
}

pub async fn handle_upgrade(mut req: Request<Incoming>, host: String, app: Arc<App>) -> Result<Response<Body>> {
    let key = req.headers().get(header::SEC_WEBSOCKET_KEY).context("missing Sec-WebSocket-Key")?.clone();
    let accept = derive_accept_key(key.as_bytes());

    let params = query_params(req.uri().query());
    let compression = Compression::from_query(params.get("compress").map(String::as_str));
    let encoding = params.get("encoding").cloned().unwrap_or_else(|| "json".to_string());
    let transparent = encoding != "json" || app.gateway_passthrough.load(Ordering::Relaxed) || app.safe.is_active();
    info!(
        "gateway: connecting to {host} (v={}, encoding={encoding}, compress={compression:?}){}",
        params.get("v").map(String::as_str).unwrap_or("?"),
        if transparent { " in passthrough mode" } else { "" }
    );

    let path_and_query = req.uri().path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| "/".into());
    let mut upstream_req = format!("wss://{host}{path_and_query}").into_client_request()?;
    for (name, value) in req.headers() {
        if forward_header(name) {
            upstream_req.headers_mut().append(name.clone(), value.clone());
        }
    }

    let tcp = TcpStream::connect((host.as_str(), 443)).await?;
    tcp.set_nodelay(true)?;
    let tls = app.upstream_tls.connect(ServerName::try_from(host.clone())?, tcp).await.context("TLS to the gateway")?;
    let (upstream, _) = tokio_tungstenite::client_async_with_config(upstream_req, tls, Some(ws_config()))
        .await
        .context("WebSocket handshake with the gateway")?;

    let on_upgrade = hyper::upgrade::on(&mut req);
    tokio::spawn(async move {
        match on_upgrade.await {
            Ok(upgraded) => {
                let client =
                    WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, Some(ws_config())).await;
                match relay(client, upstream, compression, transparent, &app).await {
                    Ok(()) => info!("gateway: connection closed"),
                    Err(e) => warn!("gateway: {e:#}"),
                }
            }
            Err(e) => warn!("gateway: upgrade failed: {e}"),
        }
    });

    Ok(Response::builder()
        .status(StatusCode::SWITCHING_PROTOCOLS)
        .header(header::CONNECTION, "Upgrade")
        .header(header::UPGRADE, "websocket")
        .header(header::SEC_WEBSOCKET_ACCEPT, accept)
        .body(empty())?)
}

/// Transforms the Discord → Phoenix messages.
struct Pipeline {
    inflate: Inflater,
    deflate: Deflater,
    compression: Compression,
    transparent: bool,
    sent_any: bool,
    /// Last sequence number received, reused for our injected events.
    last_seq: Option<u64>,
    /// READY/RESUMED received: events can be injected.
    session_ready: bool,
}

impl Pipeline {
    fn new(compression: Compression, transparent: bool) -> Result<Self> {
        Ok(Self {
            inflate: Inflater::new(compression)?,
            deflate: Deflater::new(compression)?,
            compression,
            transparent,
            sent_any: false,
            last_seq: None,
            session_ready: false,
        })
    }

    fn encode(&mut self, payload: Vec<u8>) -> Result<Message> {
        Ok(match self.compression {
            Compression::None => Message::Text(String::from_utf8(payload)?.into()),
            _ => Message::Binary(self.deflate.push(&payload)?.into()),
        })
    }

    /// Event created by cinder (typing, restore…).
    fn inject(&mut self, t: &str, d: Value) -> Result<Option<Message>> {
        if self.transparent || !self.session_ready {
            return Ok(None);
        }
        let payload = serde_json::to_vec(&json!({ "op": 0, "t": t, "s": self.last_seq, "d": d }))?;
        self.encode(payload).map(Some)
    }

    fn process(&mut self, app: &Arc<App>, msg: Message) -> Result<Vec<Message>> {
        if self.transparent {
            return Ok(vec![msg]);
        }
        let data: &[u8] = match &msg {
            Message::Text(t) => t.as_bytes(),
            Message::Binary(b) => b.as_ref(),
            _ => return Ok(vec![msg]),
        };
        let payload = match self.inflate.push(data) {
            Ok(Some(p)) => p,
            Ok(None) => return Ok(Vec::new()),
            Err(e) if !self.sent_any => {
                // Nothing was sent to Phoenix yet: we can switch to passthrough
                // without breaking its decompressor.
                warn!("gateway: cannot decompress ({e}), switching to passthrough");
                app.gateway_passthrough.store(true, Ordering::Relaxed);
                self.transparent = true;
                return Ok(vec![msg]);
            }
            Err(e) => {
                app.gateway_passthrough.store(true, Ordering::Relaxed);
                return Err(e.context("gateway decompression"));
            }
        };

        let outcome = plugins::on_gateway_payload(app, payload);
        if outcome.seq.is_some() {
            self.last_seq = outcome.seq;
        }
        let mut out = Vec::new();
        for p in outcome.payloads {
            out.push(self.encode(p)?);
        }
        self.sent_any |= !out.is_empty();
        if outcome.session_ready {
            self.session_ready = true;
        }
        Ok(out)
    }
}

async fn relay<C, U>(
    client: WebSocketStream<C>,
    upstream: WebSocketStream<U>,
    compression: Compression,
    transparent: bool,
    app: &Arc<App>,
) -> Result<()>
where
    C: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    U: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (mut client_tx, mut client_rx) = client.split();
    let (mut upstream_tx, mut upstream_rx) = upstream.split();
    let mut pipeline = Pipeline::new(compression, transparent)?;

    // Payloads cinder sends to Discord itself (its own presence updates).
    let (upstream_inject_tx, mut upstream_inject_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let to_discord = async {
        loop {
            tokio::select! {
                msg = client_rx.next() => {
                    let Some(msg) = msg else { break };
                    match msg? {
                        // Phoenix's presence updates go through the status mods.
                        Message::Text(text) => {
                            let out = match crate::plugins::from_phoenix(app, &text) {
                                Some(rewritten) => rewritten.into(),
                                None => text,
                            };
                            upstream_tx.send(Message::Text(out)).await?;
                        }
                        msg @ Message::Binary(_) => upstream_tx.send(msg).await?,
                        Message::Close(frame) => {
                            upstream_tx.send(Message::Close(frame)).await.ok();
                            break;
                        }
                        _ => {}
                    }
                }
                Some(payload) = upstream_inject_rx.recv() => {
                    upstream_tx.send(Message::Text(payload.to_string().into())).await?;
                }
            }
        }
        anyhow::Ok(())
    };

    // When Discord finished loading (READY) on this connection.
    let mut loaded_at: Option<std::time::Instant> = None;
    let (inject_tx, mut inject_rx) = tokio::sync::mpsc::unbounded_channel();
    let to_phoenix = async {
        let mut registered = false;
        loop {
            tokio::select! {
                msg = upstream_rx.next() => {
                    let Some(msg) = msg else { break };
                    match msg? {
                        msg @ (Message::Text(_) | Message::Binary(_)) => {
                            for out in pipeline.process(app, msg)? {
                                client_tx.send(out).await?;
                            }
                            if pipeline.session_ready && !registered {
                                loaded_at = Some(std::time::Instant::now());
                                // This connection becomes the target of injected events.
                                *app.injector.lock().unwrap() = Some(inject_tx.clone());
                                *app.upstream.lock().unwrap() = Some(upstream_inject_tx.clone());
                                registered = true;
                                let cfg = app.cfg();
                                app.health.connected(&cfg, crate::launcher::discord_version(&cfg.launcher));
                                if let Some((title, text)) = app.health.notice(&cfg) {
                                    app.notify(&title, &text);
                                }
                            }
                        }
                        Message::Close(frame) => {
                            // Discord could not read what it got (cinder may have changed it).
                            if let Some(code) = frame.as_ref().map(|f| u16::from(f.code)) {
                                if crate::safe_mode::is_refusal(code) {
                                    app.safe.failed_load(app, &format!("Discord closed the gateway with code {code}"));
                                }
                            }
                            client_tx.send(Message::Close(frame)).await.ok();
                            break;
                        }
                        _ => {}
                    }
                }
                Some((t, d)) = inject_rx.recv() => {
                    if let Some(out) = pipeline.inject(&t, d)? {
                        client_tx.send(out).await?;
                    }
                }
            }
        }
        anyhow::Ok(())
    };

    let result = tokio::select! {
        r = to_discord => r,
        r = to_phoenix => r,
    };
    if let Some(t) = loaded_at {
        app.safe.session_ended(app, t.elapsed());
        app.health.disconnected();
    }
    // This connection is closed: nothing is injected into it anymore.
    let mut injector = app.injector.lock().unwrap();
    if injector.as_ref().is_some_and(|tx| tx.same_channel(&inject_tx)) {
        *injector = None;
    }
    let mut upstream = app.upstream.lock().unwrap();
    if upstream.as_ref().is_some_and(|tx| tx.same_channel(&upstream_inject_tx)) {
        *upstream = None;
    }
    result
}
