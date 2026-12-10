// SPDX-License-Identifier: GPL-3.0-or-later
//! Strict RFC 6455 WebSocket client & server framing (text, ping, pong, close) with
//! 64 KiB payload caps and CSPRNG client masking.

use b2b_network_engine::{base64_encode, random_bytes, sha1};
use std::fmt;
use std::io::{Read, Write};
use std::net::TcpStream;

pub const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
pub const MAX_WS_PAYLOAD: usize = 65_536;

pub const OP_TEXT: u8 = 0x1;
pub const OP_CLOSE: u8 = 0x8;
pub const OP_PING: u8 = 0x9;
pub const OP_PONG: u8 = 0xA;

#[derive(Debug, Clone)]
pub struct WsError(pub String);

impl fmt::Display for WsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "WebSocket error: {}", self.0)
    }
}

impl std::error::Error for WsError {}

impl From<std::io::Error> for WsError {
    fn from(e: std::io::Error) -> Self {
        Self(e.to_string())
    }
}

pub fn compute_ws_accept_key(client_key: &str) -> String {
    let mut input = Vec::with_capacity(client_key.len() + WS_GUID.len());
    input.extend_from_slice(client_key.trim().as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    let digest = sha1(&input);
    base64_encode(&digest)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsFrame {
    Text(String),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close,
}

/// Write an RFC 6455 WebSocket frame (`masked = true` for client->server, `false` for server->client).
pub fn write_ws_frame<W: Write>(
    stream: &mut W,
    opcode: u8,
    payload: &[u8],
    masked: bool,
) -> Result<(), WsError> {
    if payload.len() > MAX_WS_PAYLOAD {
        return Err(WsError("WebSocket frame exceeds MAX_WS_PAYLOAD".into()));
    }
    let mut header = Vec::with_capacity(14);
    header.push(0x80 | (opcode & 0x0F)); // FIN=1
    let mask_bit = if masked { 0x80 } else { 0x00 };
    if payload.len() < 126 {
        header.push(mask_bit | (payload.len() as u8));
    } else if payload.len() <= 65_535 {
        header.push(mask_bit | 126);
        header.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        header.push(mask_bit | 127);
        header.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }

    if masked {
        let mut mask = [0u8; 4];
        random_bytes(&mut mask).map_err(|e| WsError(e.to_string()))?;
        header.extend_from_slice(&mask);
        stream.write_all(&header)?;
        let mut masked_body = vec![0u8; payload.len()];
        for (i, &b) in payload.iter().enumerate() {
            masked_body[i] = b ^ mask[i & 3];
        }
        stream.write_all(&masked_body)?;
    } else {
        stream.write_all(&header)?;
        stream.write_all(payload)?;
    }
    stream.flush()?;
    Ok(())
}

/// Read one RFC 6455 WebSocket frame. Enforces `expect_masked` per RFC 6455 §5.1.
pub fn read_ws_frame<R: Read>(stream: &mut R, expect_masked: bool) -> Result<WsFrame, WsError> {
    let mut hdr = [0u8; 2];
    stream.read_exact(&mut hdr)?;
    let opcode = hdr[0] & 0x0F;
    let is_masked = (hdr[1] & 0x80) != 0;
    if expect_masked && !is_masked {
        return Err(WsError("RFC 6455 violation: client frame was unmasked".into()));
    }
    let mut len = (hdr[1] & 0x7F) as u64;
    if len == 126 {
        let mut b = [0u8; 2];
        stream.read_exact(&mut b)?;
        len = u16::from_be_bytes(b) as u64;
    } else if len == 127 {
        let mut b = [0u8; 8];
        stream.read_exact(&mut b)?;
        len = u64::from_be_bytes(b);
    }
    if len as usize > MAX_WS_PAYLOAD {
        return Err(WsError("incoming WebSocket payload exceeds 64 KiB cap".into()));
    }

    let mut mask = [0u8; 4];
    if is_masked {
        stream.read_exact(&mut mask)?;
    }
    let mut payload = vec![0u8; len as usize];
    if !payload.is_empty() {
        stream.read_exact(&mut payload)?;
        if is_masked {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }
        }
    }

    match opcode {
        OP_TEXT => {
            let s = String::from_utf8(payload)
                .map_err(|_| WsError("WebSocket text frame is invalid UTF-8".into()))?;
            Ok(WsFrame::Text(s))
        }
        OP_PING => Ok(WsFrame::Ping(payload)),
        OP_PONG => Ok(WsFrame::Pong(payload)),
        OP_CLOSE => Ok(WsFrame::Close),
        other => Err(WsError(format!("unsupported WebSocket opcode 0x{:x}", other))),
    }
}

/// Perform an RFC 6455 client HTTP Upgrade handshake over a connected [`TcpStream`].
pub fn ws_client_handshake(stream: &mut TcpStream, host_header: &str, path: &str) -> Result<(), WsError> {
    let mut key_raw = [0u8; 16];
    random_bytes(&mut key_raw).map_err(|e| WsError(e.to_string()))?;
    let client_key = base64_encode(&key_raw);
    let expected_accept = compute_ws_accept_key(&client_key);

    let req = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
        path, host_header, client_key
    );
    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    // Read HTTP response headers up to \r\n\r\n
    let mut resp_bytes = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while resp_bytes.len() < 4096 {
        stream.read_exact(&mut byte)?;
        resp_bytes.push(byte[0]);
        if resp_bytes.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    let resp = String::from_utf8(resp_bytes)
        .map_err(|_| WsError("invalid HTTP upgrade response".into()))?;
    if !resp.starts_with("HTTP/1.1 101") {
        return Err(WsError(format!(
            "WebSocket upgrade rejected: {}",
            resp.lines().next().unwrap_or("")
        )));
    }
    let accept_ok = resp.lines().any(|line| {
        if let Some((k, v)) = line.split_once(':') {
            k.trim().eq_ignore_ascii_case("sec-websocket-accept")
                && v.trim() == expected_accept
        } else {
            false
        }
    });
    if !accept_ok {
        return Err(WsError("Sec-WebSocket-Accept verification failed".into()));
    }
    Ok(())
}
