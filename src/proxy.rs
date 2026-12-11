//! Proxy HTTP local (méthode CONNECT).
//!
//! - Domaines Discord interceptés : TLS terminé ici, requêtes passées aux plugins.
//! - Tout le reste : tunnel TCP brut, rien n'est déchiffré.

use std::convert::Infallible;
use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as TaskContext, Poll};

use anyhow::{bail, Context, Result};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tracing::{debug, warn};

use crate::gateway;
use crate::http_hooks::{self, full};
use crate::state::App;

pub async fn serve(listener: TcpListener, app: Arc<App>) -> Result<()> {
    loop {
        let (sock, _) = listener.accept().await?;
        let app = app.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_client(sock, app).await {
                debug!("connexion proxy : {e:#}");
            }
        });
    }
}

fn find_head_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4)
}

fn split_host_port(target: &str, default_port: u16) -> Result<(String, u16)> {
    if let Some(rest) = target.strip_prefix('[') {
        let (host, after) = rest.split_once(']').context("adresse IPv6 invalide")?;
        let port = after.strip_prefix(':').and_then(|p| p.parse().ok()).unwrap_or(default_port);
        return Ok((host.to_string(), port));
    }
    match target.rsplit_once(':') {
        Some((host, port)) => Ok((host.to_string(), port.parse().context("port invalide")?)),
        None => Ok((target.to_string(), default_port)),
    }
}

async fn handle_client(mut sock: TcpStream, app: Arc<App>) -> Result<()> {
    sock.set_nodelay(true)?;
    let mut buf = Vec::with_capacity(2048);
    let head_end = loop {
        let mut tmp = [0u8; 4096];
        let n = sock.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(end) = find_head_end(&buf) {
            break end;
        }
        if buf.len() > 64 * 1024 {
            bail!("en-tête de requête trop long");
        }
    };

    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut headers);
    req.parse(&buf[..head_end])?;
    let method = req.method.unwrap_or_default().to_string();
    let target = req.path.unwrap_or_default().to_string();
    let rest = buf[head_end..].to_vec();

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = split_host_port(&target, 443)?;
        sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await?;
        if port == 443 && App::should_intercept(&host) {
            intercept(Prefixed::new(rest, sock), host.to_ascii_lowercase(), app).await
        } else {
            tunnel(sock, rest, &host, port).await
        }
    } else {
        plain_http(sock, &buf[..head_end], rest, &target).await
    }
}

async fn tunnel(mut sock: TcpStream, rest: Vec<u8>, host: &str, port: u16) -> Result<()> {
    let mut upstream = TcpStream::connect((host, port)).await?;
    upstream.set_nodelay(true)?;
    if !rest.is_empty() {
        upstream.write_all(&rest).await?;
    }
    tokio::io::copy_bidirectional(&mut sock, &mut upstream).await?;
    Ok(())
}

/// Requête HTTP en clair via le proxy (`GET http://hôte/chemin`) : relayée telle quelle.
async fn plain_http(mut sock: TcpStream, head: &[u8], rest: Vec<u8>, target: &str) -> Result<()> {
    let Some(without_scheme) = target.strip_prefix("http://") else {
        sock.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n").await?;
        return Ok(());
    };
    let (authority, path) = match without_scheme.find('/') {
        Some(i) => (&without_scheme[..i], &without_scheme[i..]),
        None => (without_scheme, "/"),
    };
    let (host, port) = split_host_port(authority, 80)?;
    let head = String::from_utf8_lossy(head).replacen(target, path, 1);
    let mut upstream = TcpStream::connect((host.as_str(), port)).await?;
    upstream.write_all(head.as_bytes()).await?;
    upstream.write_all(&rest).await?;
    tokio::io::copy_bidirectional(&mut sock, &mut upstream).await?;
    Ok(())
}

async fn intercept(stream: Prefixed<TcpStream>, host: String, app: Arc<App>) -> Result<()> {
    let acceptor = TlsAcceptor::from(app.ca.server_config(&host)?);
    let tls = match acceptor.accept(stream).await {
        Ok(tls) => tls,
        Err(e) => {
            warn!("TLS refusé par Phoenix pour {host} : {e} (certificat installé ?)");
            return Ok(());
        }
    };
    let svc_host = host.clone();
    let service = service_fn(move |req| {
        let app = app.clone();
        let host = svc_host.clone();
        async move {
            let result = if gateway::is_upgrade(&req) {
                gateway::handle_upgrade(req, host.clone(), app).await
            } else {
                http_hooks::handle(req, host.clone(), app).await
            };
            Ok::<_, Infallible>(result.unwrap_or_else(|e| {
                warn!("{host} : {e:#}");
                hyper::Response::builder()
                    .status(502)
                    .body(full("cinder : erreur du proxy"))
                    .expect("réponse 502")
            }))
        }
    });
    http1::Builder::new()
        .serve_connection(TokioIo::new(tls), service)
        .with_upgrades()
        .await
        .ok();
    Ok(())
}

/// Flux qui relit d'abord des octets déjà lus avant de lire la socket.
pub struct Prefixed<S> {
    prefix: Vec<u8>,
    pos: usize,
    inner: S,
}

impl<S> Prefixed<S> {
    pub fn new(prefix: Vec<u8>, inner: S) -> Self {
        Self { prefix, pos: 0, inner }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Prefixed<S> {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.pos < self.prefix.len() {
            let n = buf.remaining().min(self.prefix.len() - self.pos);
            let start = self.pos;
            buf.put_slice(&self.prefix[start..start + n]);
            self.pos += n;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Prefixed<S> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_connect_targets() {
        assert_eq!(split_host_port("discord.com:443", 443).unwrap(), ("discord.com".into(), 443));
        assert_eq!(split_host_port("example.org", 80).unwrap(), ("example.org".into(), 80));
        assert_eq!(split_host_port("[::1]:8080", 80).unwrap(), ("::1".into(), 8080));
    }
}
