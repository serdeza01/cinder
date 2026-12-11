//! Gateway compression (`compress=zlib-stream` or `compress=zstd-stream`).
//!
//! In both cases a single compressed stream spans the whole connection and each
//! payload is flushed at the end of a WebSocket message. The proxy therefore keeps
//! a decoder for Discord's stream and its own encoder for the stream sent back
//! to Phoenix.

use anyhow::{bail, Result};
use flate2::{Compress, Compression as Level, Decompress, FlushCompress, FlushDecompress, Status};
use zstd::stream::raw::{Decoder, Encoder, InBuffer, Operation, OutBuffer};

const ZLIB_SUFFIX: [u8; 4] = [0x00, 0x00, 0xff, 0xff];
const CHUNK: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    None,
    Zlib,
    Zstd,
}

impl Compression {
    pub fn from_query(value: Option<&str>) -> Self {
        match value {
            Some("zlib-stream") => Self::Zlib,
            Some("zstd-stream") => Self::Zstd,
            _ => Self::None,
        }
    }
}

pub enum Inflater {
    None,
    Zlib { d: Decompress, buf: Vec<u8> },
    Zstd { d: Decoder<'static>, chunk: Vec<u8> },
}

impl Inflater {
    pub fn new(c: Compression) -> Result<Self> {
        Ok(match c {
            Compression::None => Self::None,
            Compression::Zlib => Self::Zlib { d: Decompress::new(true), buf: Vec::new() },
            Compression::Zstd => Self::Zstd { d: Decoder::new()?, chunk: vec![0; CHUNK] },
        })
    }

    /// Returns the decompressed payload, or `None` if the message is incomplete
    /// (zlib: a payload can span several messages).
    pub fn push(&mut self, data: &[u8]) -> Result<Option<Vec<u8>>> {
        match self {
            Self::None => Ok(Some(data.to_vec())),
            Self::Zlib { d, buf } => {
                buf.extend_from_slice(data);
                if buf.len() < 4 || buf[buf.len() - 4..] != ZLIB_SUFFIX {
                    return Ok(None);
                }
                let input = std::mem::take(buf);
                Ok(Some(zlib_inflate(d, &input)?))
            }
            Self::Zstd { d, chunk } => Ok(Some(zstd_decode(d, chunk, data)?)),
        }
    }
}

pub enum Deflater {
    None,
    Zlib(Compress),
    Zstd { e: Encoder<'static>, chunk: Vec<u8> },
}

impl Deflater {
    pub fn new(c: Compression) -> Result<Self> {
        Ok(match c {
            Compression::None => Self::None,
            // Phoenix runs on the same computer: speed matters, not size.
            Compression::Zlib => Self::Zlib(Compress::new(Level::fast(), true)),
            Compression::Zstd => Self::Zstd { e: Encoder::new(1)?, chunk: vec![0; CHUNK] },
        })
    }

    pub fn push(&mut self, payload: &[u8]) -> Result<Vec<u8>> {
        match self {
            Self::None => Ok(payload.to_vec()),
            Self::Zlib(c) => zlib_deflate(c, payload),
            Self::Zstd { e, chunk } => zstd_encode(e, chunk, payload),
        }
    }
}

fn zlib_inflate(d: &mut Decompress, input: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 6 + 1024);
    let mut pos = 0;
    loop {
        if out.capacity() - out.len() < 32 * 1024 {
            out.reserve(CHUNK);
        }
        let in_before = d.total_in();
        let out_before = d.total_out();
        let status = d.decompress_vec(&input[pos..], &mut out, FlushDecompress::Sync)?;
        let consumed = (d.total_in() - in_before) as usize;
        let produced = d.total_out() - out_before;
        pos += consumed;
        if status == Status::StreamEnd {
            break;
        }
        if pos >= input.len() && out.len() < out.capacity() {
            break;
        }
        if consumed == 0 && produced == 0 {
            if pos >= input.len() {
                break;
            }
            bail!("zlib stream is stuck");
        }
    }
    Ok(out)
}

fn zlib_deflate(c: &mut Compress, payload: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(payload.len() / 2 + 1024);
    let mut pos = 0;
    loop {
        if out.capacity() - out.len() < 1024 {
            out.reserve(64 * 1024);
        }
        let before = c.total_in();
        c.compress_vec(&payload[pos..], &mut out, FlushCompress::Sync)?;
        pos += (c.total_in() - before) as usize;
        if pos >= payload.len() && out.len() < out.capacity() {
            break;
        }
    }
    Ok(out)
}

fn zstd_decode(d: &mut Decoder<'static>, chunk: &mut [u8], data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() * 8);
    let mut input = InBuffer::around(data);
    loop {
        let n = {
            let mut output = OutBuffer::around(&mut *chunk);
            d.run(&mut input, &mut output)?;
            output.pos()
        };
        out.extend_from_slice(&chunk[..n]);
        if input.pos() >= data.len() && n < chunk.len() {
            break;
        }
    }
    Ok(out)
}

fn zstd_encode(e: &mut Encoder<'static>, chunk: &mut [u8], payload: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(payload.len() / 3 + 64);
    let mut input = InBuffer::around(payload);
    while input.pos() < payload.len() {
        let n = {
            let mut output = OutBuffer::around(&mut *chunk);
            e.run(&mut input, &mut output)?;
            output.pos()
        };
        out.extend_from_slice(&chunk[..n]);
    }
    loop {
        let (n, remaining) = {
            let mut output = OutBuffer::around(&mut *chunk);
            let remaining = e.flush(&mut output)?;
            (output.pos(), remaining)
        };
        out.extend_from_slice(&chunk[..n]);
        if remaining == 0 {
            break;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payloads() -> Vec<Vec<u8>> {
        let big: String = (0..20_000).map(|i| format!("{{\"id\":\"{i}\",\"content\":\"salut {i}\"}},")).collect();
        vec![
            br#"{"op":10,"d":{"heartbeat_interval":41250}}"#.to_vec(),
            format!(r#"{{"op":0,"t":"READY","s":1,"d":[{big}null]}}"#).into_bytes(),
            br#"{"op":11}"#.to_vec(),
            "{\"op\":0,\"t\":\"MESSAGE_CREATE\",\"d\":{\"content\":\"hehe ✏️\"}}".as_bytes().to_vec(),
        ]
    }

    fn roundtrip(c: Compression) {
        let mut writer = Deflater::new(c).unwrap();
        let mut reader = Inflater::new(c).unwrap();
        for p in payloads() {
            let wire = writer.push(&p).unwrap();
            if c == Compression::Zlib {
                assert_eq!(&wire[wire.len() - 4..], &ZLIB_SUFFIX);
            }
            let back = reader.push(&wire).unwrap().expect("payload complet");
            assert_eq!(back, p);
        }
    }

    #[test]
    fn zstd_stream_roundtrip() {
        roundtrip(Compression::Zstd);
    }

    #[test]
    fn zlib_stream_roundtrip() {
        roundtrip(Compression::Zlib);
    }

    #[test]
    fn zlib_payload_split_over_messages() {
        let mut writer = Deflater::new(Compression::Zlib).unwrap();
        let mut reader = Inflater::new(Compression::Zlib).unwrap();
        let p = payloads().remove(1);
        let wire = writer.push(&p).unwrap();
        let (a, b) = wire.split_at(wire.len() / 2);
        assert!(reader.push(a).unwrap().is_none());
        assert_eq!(reader.push(b).unwrap().unwrap(), p);
    }

    #[test]
    fn zstd_decodes_reference_encoder_stream() {
        // Stream produced by zstd's high-level API, flushed after each message,
        // like Discord does.
        use std::io::Write;
        let mut enc = zstd::stream::write::Encoder::new(Vec::new(), 3).unwrap();
        let mut reader = Inflater::new(Compression::Zstd).unwrap();
        for p in payloads() {
            let start = enc.get_ref().len();
            enc.write_all(&p).unwrap();
            enc.flush().unwrap();
            let wire = enc.get_ref()[start..].to_vec();
            assert_eq!(reader.push(&wire).unwrap().unwrap(), p);
        }
    }
}
