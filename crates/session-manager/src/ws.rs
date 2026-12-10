// SPDX-License-Identifier: GPL-3.0-or-later
//! Strict RFC 6455 WebSocket client & server framing (text, continuation reassembly,
//! ping, pong, close) with stateful timeout-safe `WsReader`, 64 KiB payload caps,
//! RSV/control/mask validation, and CSPRNG client masking.

use b2b_network_engine::{base64_encode, random_bytes, sha1};
use std::fmt;
use std::io::{self, Read, Write};

pub const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
pub const MAX_WS_PAYLOAD: usize = 65_536;
pub const MAX_HTTP_HEADER_BYTES: usize = 8192;

pub const OP_CONTINUATION: u8 = 0x0;
pub const OP_TEXT: u8 = 0x1;
pub const OP_BINARY: u8 = 0x2;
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

impl From<io::Error> for WsError {
    fn from(e: io::Error) -> Self {
        Self(e.to_string())
    }
}

pub fn compute_ws_accept_key(client_key: &str) -> String {
    let mut input = Vec::with_capacity(client_key.len() + WS_GUID.len());
    input.extend_from_slice(client_key.trim().as_bytes());
    input.extend_from_slice(WS_GUID.as_bytes());
    let digest = sha1(&input).unwrap_or([0u8; 20]);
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
    if opcode >= 0x8 && payload.len() > 125 {
        return Err(WsError("RFC 6455 control frame payload exceeds 125 bytes".into()));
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

/// Stateful, timeout-safe RFC 6455 WebSocket frame reader & fragment reassembler.
///
/// Preserves unread partial bytes across `WouldBlock`/`TimedOut` polls so short read
/// timeouts can never desynchronize the WebSocket framing boundary.
#[derive(Debug, Default)]
pub struct WsReader {
    buf: Vec<u8>,
    frag_buf: Vec<u8>,
    in_fragment: bool,
}

impl WsReader {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(4096),
            frag_buf: Vec::new(),
            in_fragment: false,
        }
    }

    /// Attempt to parse one raw WebSocket frame from `self.buf`, returning `Ok(None)` if
    /// more wire bytes are needed. Consumes parsed bytes from `self.buf` only when complete.
    fn try_parse_raw_frame(
        &mut self,
        expect_masked: bool,
    ) -> Result<Option<(bool, u8, Vec<u8>)>, WsError> {
        if self.buf.len() < 2 {
            return Ok(None);
        }
        let b0 = self.buf[0];
        let b1 = self.buf[1];

        // RFC 6455 §5.2: RSV1..3 MUST be 0 when no extension was negotiated
        if (b0 & 0x70) != 0 {
            return Err(WsError("RFC 6455 violation: non-zero RSV bits".into()));
        }
        let fin = (b0 & 0x80) != 0;
        let opcode = b0 & 0x0F;
        let is_masked = (b1 & 0x80) != 0;

        if expect_masked && !is_masked {
            return Err(WsError("RFC 6455 violation: client frame was unmasked".into()));
        }
        if !expect_masked && is_masked {
            return Err(WsError("RFC 6455 violation: server frame was masked".into()));
        }

        let is_control = opcode >= 0x8;
        let len_code = b1 & 0x7F;
        if is_control && (!fin || len_code > 125) {
            return Err(WsError(
                "RFC 6455 violation: control frame fragmented or > 125 bytes".into(),
            ));
        }

        let mut header_len = 2usize;
        let payload_len: u64 = if len_code < 126 {
            len_code as u64
        } else if len_code == 126 {
            if self.buf.len() < 4 {
                return Ok(None);
            }
            header_len = 4;
            u16::from_be_bytes([self.buf[2], self.buf[3]]) as u64
        } else {
            if self.buf.len() < 10 {
                return Ok(None);
            }
            header_len = 10;
            let raw_len = u64::from_be_bytes([
                self.buf[2],
                self.buf[3],
                self.buf[4],
                self.buf[5],
                self.buf[6],
                self.buf[7],
                self.buf[8],
                self.buf[9],
            ]);
            if (raw_len & (1u64 << 63)) != 0 {
                return Err(WsError(
                    "RFC 6455 violation: 64-bit length MSB must be 0".into(),
                ));
            }
            raw_len
        };

        if payload_len > MAX_WS_PAYLOAD as u64 {
            return Err(WsError("incoming WebSocket payload exceeds 64 KiB cap".into()));
        }
        let payload_len = payload_len as usize;
        let mask_offset = header_len;
        if is_masked {
            header_len += 4;
        }
        let total_len = header_len + payload_len;
        if self.buf.len() < total_len {
            return Ok(None);
        }

        let mut payload = self.buf[header_len..total_len].to_vec();
        if is_masked {
            let mask = [
                self.buf[mask_offset],
                self.buf[mask_offset + 1],
                self.buf[mask_offset + 2],
                self.buf[mask_offset + 3],
            ];
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask[i & 3];
            }
        }
        self.buf.drain(..total_len);
        Ok(Some((fin, opcode, payload)))
    }

    /// Poll for the next complete logical WebSocket message (reassembling fragmented text frames).
    /// Returns `Ok(None)` if the underlying stream timed out / would block, keeping all buffered
    /// partial bytes intact for the next call!
    pub fn try_read_frame<R: Read>(
        &mut self,
        stream: &mut R,
        expect_masked: bool,
    ) -> Result<Option<WsFrame>, WsError> {
        let mut tmp = [0u8; 4096];
        loop {
            if let Some((fin, opcode, payload)) = self.try_parse_raw_frame(expect_masked)? {
                match opcode {
                    OP_PING => return Ok(Some(WsFrame::Ping(payload))),
                    OP_PONG => return Ok(Some(WsFrame::Pong(payload))),
                    OP_CLOSE => return Ok(Some(WsFrame::Close)),
                    OP_TEXT => {
                        if self.in_fragment {
                            return Err(WsError(
                                "RFC 6455 violation: new text frame before previous fragment completed"
                                    .into(),
                            ));
                        }
                        if fin {
                            let s = String::from_utf8(payload).map_err(|_| {
                                WsError("WebSocket text frame is invalid UTF-8".into())
                            })?;
                            return Ok(Some(WsFrame::Text(s)));
                        }
                        self.frag_buf.clear();
                        self.frag_buf.extend_from_slice(&payload);
                        self.in_fragment = true;
                        continue;
                    }
                    OP_CONTINUATION => {
                        if !self.in_fragment {
                            return Err(WsError(
                                "RFC 6455 violation: unexpected continuation frame".into(),
                            ));
                        }
                        if self.frag_buf.len() + payload.len() > MAX_WS_PAYLOAD {
                            self.frag_buf.clear();
                            self.in_fragment = false;
                            return Err(WsError(
                                "fragmented WebSocket message exceeds 64 KiB cap".into(),
                            ));
                        }
                        self.frag_buf.extend_from_slice(&payload);
                        if fin {
                            self.in_fragment = false;
                            let assembled = std::mem::take(&mut self.frag_buf);
                            let s = String::from_utf8(assembled).map_err(|_| {
                                WsError("reassembled WebSocket text is invalid UTF-8".into())
                            })?;
                            return Ok(Some(WsFrame::Text(s)));
                        }
                        continue;
                    }
                    other => {
                        return Err(WsError(format!(
                            "unsupported WebSocket opcode 0x{:x}",
                            other
                        )));
                    }
                }
            }

            // Need more bytes from stream
            match stream.read(&mut tmp) {
                Ok(0) => return Err(WsError("WebSocket connection closed (EOF)".into())),
                Ok(n) => {
                    if self.buf.len() + n > MAX_WS_PAYLOAD + 64 {
                        return Err(WsError("WebSocket read buffer overflow".into()));
                    }
                    self.buf.extend_from_slice(&tmp[..n]);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(WsError(e.to_string())),
            }
        }
    }
}

/// Blocking convenience wrapper that reads one complete WebSocket frame.
pub fn read_ws_frame<R: Read>(stream: &mut R, expect_masked: bool) -> Result<WsFrame, WsError> {
    let mut reader = WsReader::new();
    match reader.try_read_frame(stream, expect_masked)? {
        Some(f) => Ok(f),
        None => Err(WsError("WebSocket read timed out".into())),
    }
}

/// Perform an RFC 6455 client HTTP Upgrade handshake over any `Read + Write` stream
/// (works over both plain `TcpStream` for `ws://` and `TlsClientStream<TcpStream>` for `wss://`).
pub fn ws_client_handshake<S: Read + Write>(
    stream: &mut S,
    host_header: &str,
    path: &str,
) -> Result<(), WsError> {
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

    // Read HTTP response headers byte-by-byte until \r\n\r\n so zero WS payload bytes are over-read
    let mut resp_bytes = Vec::with_capacity(512);
    let mut byte = [0u8; 1];
    while resp_bytes.len() < MAX_HTTP_HEADER_BYTES {
        stream.read_exact(&mut byte)?;
        resp_bytes.push(byte[0]);
        if resp_bytes.ends_with(b"\r\n\r\n") {
            break;
        }
    }
    if !resp_bytes.ends_with(b"\r\n\r\n") {
        return Err(WsError(
            "HTTP upgrade response exceeded header limit without terminator".into(),
        ));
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    struct ChunkedTimeoutReader {
        chunks: Vec<Result<Vec<u8>, io::ErrorKind>>,
        idx: usize,
    }

    impl Read for ChunkedTimeoutReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.idx >= self.chunks.len() {
                return Ok(0);
            }
            let item = self.chunks[self.idx].clone();
            self.idx += 1;
            match item {
                Ok(data) => {
                    let n = data.len().min(buf.len());
                    buf[..n].copy_from_slice(&data[..n]);
                    Ok(n)
                }
                Err(kind) => Err(io::Error::new(kind, "simulated timeout")),
            }
        }
    }

    #[test]
    fn ws_reader_preserves_partial_frame_across_timeout_and_reassembles_fragments() {
        // Build fragmented 2-part text message "hello " + "world" with an interleaved Ping!
        let mut wire = Vec::new();
        // Part 1: FIN=0, OP_TEXT, unmasked, "hello "
        wire.push(0x01);
        wire.push(6);
        wire.extend_from_slice(b"hello ");
        // Interleaved Ping: FIN=1, OP_PING, "p"
        wire.push(0x89);
        wire.push(1);
        wire.push(b'p');
        // Part 2: FIN=1, OP_CONTINUATION, "world"
        wire.push(0x80);
        wire.push(5);
        wire.extend_from_slice(b"world");

        // Split mid-header with TimedOut errors to verify zero framing desync
        let mut src = ChunkedTimeoutReader {
            chunks: vec![
                Ok(wire[..3].to_vec()),
                Err(io::ErrorKind::TimedOut),
                Ok(wire[3..11].to_vec()),
                Err(io::ErrorKind::WouldBlock),
                Ok(wire[11..].to_vec()),
            ],
            idx: 0,
        };

        let mut reader = WsReader::new();
        assert_eq!(reader.try_read_frame(&mut src, false).unwrap(), None);
        assert_eq!(
            reader.try_read_frame(&mut src, false).unwrap(),
            Some(WsFrame::Ping(vec![b'p']))
        );
        assert_eq!(reader.try_read_frame(&mut src, false).unwrap(), None);
        assert_eq!(
            reader.try_read_frame(&mut src, false).unwrap(),
            Some(WsFrame::Text("hello world".into()))
        );
    }

    #[test]
    fn ws_reader_rejects_rsv_bits_and_fragmented_control_frames() {
        let mut bad_rsv = Cursor::new(vec![0xC1, 0x00]); // RSV1 set
        let mut reader = WsReader::new();
        assert!(reader.try_read_frame(&mut bad_rsv, false).is_err());

        let mut frag_ping = Cursor::new(vec![0x09, 0x00]); // FIN=0 on PING
        let mut reader2 = WsReader::new();
        assert!(reader2.try_read_frame(&mut frag_ping, false).is_err());
    }
}
