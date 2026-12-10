// SPDX-License-Identifier: GPL-3.0-or-later
//! Account-free B2B session client & invite-link parser communicating over RFC 6455
//! WebSockets (`ws://` and verified OpenSSL TLS 1.2/1.3 `wss://`).

pub mod ws;

use b2b_network_engine::TlsClientStream;
use b2b_session_protocol::{
    normalize_and_validate_room_code, IceServerConfig, ParticipantInfo, SignalingMessage,
};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::Duration;
use ws::{
    write_ws_frame, ws_client_handshake, WsFrame, WsReader, OP_CLOSE, OP_PONG, OP_TEXT,
};

#[derive(Debug, Clone)]
pub struct SessionError(pub String);

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "session error: {}", self.0)
    }
}

impl std::error::Error for SessionError {}

/// Active session state owned by a participant.
#[derive(Debug, Clone)]
pub struct ActiveSession {
    pub session_id: String,
    pub room_code: String,
    pub invite_url: String,
    pub local_peer_id: String,
    pub local_peer_token: String,
    pub host_peer_id: String,
    pub is_host: bool,
    pub expires_at_unix: u64,
    pub ice_servers: Vec<IceServerConfig>,
    pub participants: Vec<ParticipantInfo>,
}

/// Structured result of parsing a `ws://` or `wss://` signaling URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedWsUrl {
    pub is_tls: bool,
    pub host: String,
    pub port: u16,
    pub connect_addr: String,
    pub host_header: String,
    pub path: String,
}

/// Parse an invitation link (`b2bconnect://join/XXXX-XXXX` or `https://.../join/XXXX-XXXX`)
/// or bare room code (`XXXX-XXXX`) into a canonical normalized room code.
pub fn parse_invite_or_room_code(input: &str) -> Result<String, SessionError> {
    let trimmed = input.trim();
    let candidate = if let Some(idx) = trimmed.rfind('/') {
        &trimmed[idx + 1..]
    } else {
        trimmed
    };
    normalize_and_validate_room_code(candidate).map_err(|e| SessionError(e.to_string()))
}

/// Parse a signaling URL (`ws://` or `wss://`, default ports `:80`/`:443`, IPv4/IPv6/hostname).
pub fn parse_ws_url(url: &str) -> Result<ParsedWsUrl, SessionError> {
    let trimmed = url.trim();
    if trimmed.contains('\r') || trimmed.contains('\n') || trimmed.contains(' ') {
        return Err(SessionError(
            "signaling URL contains illegal whitespace or control characters".into(),
        ));
    }

    let (is_tls, default_port, rest) = if let Some(r) = trimmed.strip_prefix("wss://") {
        (true, 443u16, r)
    } else if let Some(r) = trimmed.strip_prefix("ws://") {
        (false, 80u16, r)
    } else {
        return Err(SessionError(
            "signaling URL must start with ws:// or wss://".into(),
        ));
    };

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/ws"),
    };
    if authority.is_empty() {
        return Err(SessionError("signaling URL missing host".into()));
    }

    let (host, port, explicit_port, is_ipv6) = if let Some(after_open) = authority.strip_prefix('[')
    {
        let close = after_open
            .find(']')
            .ok_or_else(|| SessionError("unterminated IPv6 literal in signaling URL".into()))?;
        let host_part = &after_open[..close];
        let tail = &after_open[close + 1..];
        if host_part.is_empty() {
            return Err(SessionError("empty IPv6 host in signaling URL".into()));
        }
        if tail.is_empty() {
            (host_part.to_string(), default_port, false, true)
        } else if let Some(port_str) = tail.strip_prefix(':') {
            let p = port_str
                .parse::<u16>()
                .map_err(|_| SessionError("invalid port in signaling URL".into()))?;
            (host_part.to_string(), p, true, true)
        } else {
            return Err(SessionError("malformed authority after IPv6 literal".into()));
        }
    } else if let Some((h, port_str)) = authority.rsplit_once(':') {
        if h.is_empty() {
            return Err(SessionError("signaling URL missing host".into()));
        }
        let p = port_str
            .parse::<u16>()
            .map_err(|_| SessionError("invalid port in signaling URL".into()))?;
        (h.to_string(), p, true, false)
    } else {
        (authority.to_string(), default_port, false, false)
    };

    let connect_addr = if is_ipv6 {
        format!("[{}]:{}", host, port)
    } else {
        format!("{}:{}", host, port)
    };

    let host_header = if explicit_port && port != default_port {
        connect_addr.clone()
    } else if is_ipv6 {
        format!("[{}]", host)
    } else {
        host.clone()
    };

    Ok(ParsedWsUrl {
        is_tls,
        host,
        port,
        connect_addr,
        host_header,
        path: path.to_string(),
    })
}

enum WsTransport {
    Plain(TcpStream),
    Tls(TlsClientStream<TcpStream>),
}

impl WsTransport {
    fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.set_read_timeout(timeout),
            Self::Tls(t) => t.get_ref().set_read_timeout(timeout),
        }
    }

    fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.set_write_timeout(timeout),
            Self::Tls(t) => t.get_ref().set_write_timeout(timeout),
        }
    }
}

impl Read for WsTransport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.read(buf),
            Self::Tls(t) => t.read(buf),
        }
    }
}

impl Write for WsTransport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Self::Plain(s) => s.write(buf),
            Self::Tls(t) => t.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Plain(s) => s.flush(),
            Self::Tls(t) => t.flush(),
        }
    }
}

/// Live WebSocket signaling client supporting both `ws://` and real TLS 1.2/1.3 `wss://`.
pub struct SignalingClient {
    stream: WsTransport,
    reader: WsReader,
    url: String,
    is_tls: bool,
}

impl SignalingClient {
    /// Connect to a `ws://` or `wss://` signaling server.
    /// Honors optional `B2B_SIGNALING_CA_FILE` environment variable for self-hosted private CAs.
    pub fn connect(url: &str) -> Result<Self, SessionError> {
        let env_ca = std::env::var("B2B_SIGNALING_CA_FILE")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        Self::connect_with_ca(url, env_ca.as_deref())
    }

    /// Connect to a `ws://` or `wss://` signaling server with an explicit optional CA PEM file.
    pub fn connect_with_ca(url: &str, ca_file: Option<&Path>) -> Result<Self, SessionError> {
        let parsed = parse_ws_url(url)?;
        let addrs: Vec<_> = parsed
            .connect_addr
            .to_socket_addrs()
            .map_err(|e| SessionError(format!("resolve {} failed: {}", parsed.connect_addr, e)))?
            .collect();
        if addrs.is_empty() {
            return Err(SessionError(format!(
                "no addresses resolved for {}",
                parsed.connect_addr
            )));
        }

        let mut last_err = None;
        let mut tcp_opt = None;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
                Ok(s) => {
                    tcp_opt = Some(s);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let tcp = tcp_opt.ok_or_else(|| {
            SessionError(format!(
                "connect to {} failed: {}",
                parsed.connect_addr,
                last_err
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "unreachable".into())
            ))
        })?;

        tcp.set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|e| SessionError(e.to_string()))?;
        tcp.set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|e| SessionError(e.to_string()))?;

        let mut transport = if parsed.is_tls {
            let tls = TlsClientStream::connect(tcp, &parsed.host, ca_file).map_err(|e| {
                SessionError(format!(
                    "TLS handshake with {} failed: {}",
                    parsed.host, e
                ))
            })?;
            WsTransport::Tls(tls)
        } else {
            WsTransport::Plain(tcp)
        };

        ws_client_handshake(&mut transport, &parsed.host_header, &parsed.path)
            .map_err(|e| SessionError(e.to_string()))?;

        Ok(Self {
            stream: transport,
            reader: WsReader::new(),
            url: url.to_string(),
            is_tls: parsed.is_tls,
        })
    }

    pub fn is_tls(&self) -> bool {
        self.is_tls
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<(), SessionError> {
        self.stream
            .set_read_timeout(timeout)
            .map_err(|e| SessionError(e.to_string()))
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> Result<(), SessionError> {
        self.stream
            .set_write_timeout(timeout)
            .map_err(|e| SessionError(e.to_string()))
    }

    pub fn signaling_url(&self) -> &str {
        &self.url
    }

    pub fn send(&mut self, msg: &SignalingMessage) -> Result<(), SessionError> {
        let json = msg.to_json_string();
        write_ws_frame(&mut self.stream, OP_TEXT, json.as_bytes(), true)
            .map_err(|e| SessionError(e.to_string()))
    }

    /// Timeout-safe poll for the next signaling message.
    /// Returns `Ok(None)` when the socket read timeout expires without corrupting WebSocket framing.
    /// Automatically replies to RFC 6455 Ping frames.
    pub fn recv_poll(&mut self) -> Result<Option<SignalingMessage>, SessionError> {
        loop {
            match self.reader.try_read_frame(&mut self.stream, false) {
                Ok(None) => return Ok(None),
                Ok(Some(WsFrame::Text(txt))) => {
                    return SignalingMessage::from_json_str(&txt)
                        .map(Some)
                        .map_err(|e| SessionError(e.to_string()));
                }
                Ok(Some(WsFrame::Ping(data))) => {
                    let _ = write_ws_frame(&mut self.stream, OP_PONG, &data, true);
                }
                Ok(Some(WsFrame::Pong(_))) => continue,
                Ok(Some(WsFrame::Close)) => {
                    return Err(SessionError("signaling server closed connection".into()));
                }
                Err(e) => return Err(SessionError(e.to_string())),
            }
        }
    }

    /// Receive the next signaling message, returning an error if the configured read timeout expires.
    pub fn recv(&mut self) -> Result<SignalingMessage, SessionError> {
        match self.recv_poll()? {
            Some(msg) => Ok(msg),
            None => Err(SessionError("signaling receive timed out".into())),
        }
    }

    /// Create a new account-free B2B session as Host.
    pub fn create_session(&mut self, dj_name: &str) -> Result<ActiveSession, SessionError> {
        self.send(&SignalingMessage::CreateSession {
            dj_name: dj_name.to_string(),
            host_master: true,
            max_participants: 2,
        })?;
        match self.recv()? {
            SignalingMessage::SessionCreated {
                session_id,
                room_code,
                invite_url,
                peer_id,
                peer_token,
                expires_at_unix,
                ice_servers,
            } => Ok(ActiveSession {
                session_id,
                room_code,
                invite_url,
                host_peer_id: peer_id.clone(),
                local_peer_id: peer_id.clone(),
                local_peer_token: peer_token,
                is_host: true,
                expires_at_unix,
                ice_servers,
                participants: vec![ParticipantInfo {
                    peer_id,
                    dj_name: dj_name.to_string(),
                    is_host: true,
                    connected: true,
                }],
            }),
            SignalingMessage::Error { code, message } => {
                Err(SessionError(format!("{}: {}", code, message)))
            }
            other => Err(SessionError(format!("unexpected response: {:?}", other))),
        }
    }

    /// Join an existing session via room code or invitation link.
    pub fn join_session(
        &mut self,
        room_or_invite: &str,
        dj_name: &str,
    ) -> Result<ActiveSession, SessionError> {
        let room_code = parse_invite_or_room_code(room_or_invite)?;
        self.send(&SignalingMessage::JoinSession {
            room_code: room_code.clone(),
            dj_name: dj_name.to_string(),
        })?;
        match self.recv()? {
            SignalingMessage::SessionJoined {
                session_id,
                room_code,
                peer_id,
                peer_token,
                host_peer_id,
                participants,
                expires_at_unix,
                ice_servers,
            } => Ok(ActiveSession {
                session_id,
                invite_url: format!("b2bconnect://join/{}", room_code),
                room_code,
                local_peer_id: peer_id,
                local_peer_token: peer_token,
                host_peer_id,
                is_host: false,
                expires_at_unix,
                ice_servers,
                participants,
            }),
            SignalingMessage::Error { code, message } => {
                Err(SessionError(format!("{}: {}", code, message)))
            }
            other => Err(SessionError(format!("unexpected response: {:?}", other))),
        }
    }

    pub fn close(&mut self) {
        let _ = write_ws_frame(&mut self.stream, OP_CLOSE, &[], true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use b2b_network_engine::TlsTestServerAcceptor;
    use std::net::TcpListener;
    use std::thread;
    use ws::compute_ws_accept_key;

    #[test]
    fn parses_invite_links_and_bare_room_codes() {
        assert_eq!(
            parse_invite_or_room_code("b2bconnect://join/abcd-efgh").unwrap(),
            "ABCD-EFGH"
        );
        assert_eq!(
            parse_invite_or_room_code("https://b2b.example.org/join/23456789").unwrap(),
            "2345-6789"
        );
        assert!(parse_invite_or_room_code("b2bconnect://join/INVALID!").is_err());
    }

    #[test]
    fn parses_ws_and_wss_urls_with_default_ports_and_ipv6() {
        let u1 = parse_ws_url("wss://signal.b2bconnect.org/ws").unwrap();
        assert!(u1.is_tls);
        assert_eq!(u1.host, "signal.b2bconnect.org");
        assert_eq!(u1.port, 443);
        assert_eq!(u1.connect_addr, "signal.b2bconnect.org:443");
        assert_eq!(u1.host_header, "signal.b2bconnect.org");
        assert_eq!(u1.path, "/ws");

        let u2 = parse_ws_url("ws://[::1]:8787/ws").unwrap();
        assert!(!u2.is_tls);
        assert_eq!(u2.host, "::1");
        assert_eq!(u2.port, 8787);
        assert_eq!(u2.connect_addr, "[::1]:8787");
        assert_eq!(u2.host_header, "[::1]:8787");

        assert!(parse_ws_url("https://example.com").is_err());
        assert!(parse_ws_url("wss://bad\r\nhost/ws").is_err());
    }

    #[test]
    fn real_wss_tls_signaling_handshake_and_message_roundtrip() {
        let acceptor =
            TlsTestServerAcceptor::new_ephemeral("localhost", "DNS:localhost,IP:127.0.0.1")
                .unwrap();
        let ca_path =
            std::env::temp_dir().join(format!("b2b_wss_test_ca_{}.pem", std::process::id()));
        std::fs::write(&ca_path, acceptor.cert_pem()).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let srv = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            let mut tls = acceptor.accept(sock).unwrap();

            // Read HTTP Upgrade request over TLS
            let mut req = Vec::new();
            let mut b = [0u8; 1];
            while !req.ends_with(b"\r\n\r\n") {
                tls.read_exact(&mut b).unwrap();
                req.push(b[0]);
            }
            let req_str = String::from_utf8(req).unwrap();
            let key = req_str
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.trim().eq_ignore_ascii_case("sec-websocket-key") {
                        Some(v.trim().to_string())
                    } else {
                        None
                    }
                })
                .unwrap();
            let resp = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                compute_ws_accept_key(&key)
            );
            tls.write_all(resp.as_bytes()).unwrap();
            tls.flush().unwrap();

            let mut rdr = WsReader::new();
            let frame = rdr.try_read_frame(&mut tls, true).unwrap().unwrap();
            if let WsFrame::Text(txt) = frame {
                let msg = SignalingMessage::from_json_str(&txt).unwrap();
                if let SignalingMessage::Ping { ts_ms } = msg {
                    let pong = SignalingMessage::Pong { ts_ms }.to_json_string();
                    write_ws_frame(&mut tls, OP_TEXT, pong.as_bytes(), false).unwrap();
                }
            }
        });

        let url = format!("wss://localhost:{}/ws", port);
        let mut client = SignalingClient::connect_with_ca(&url, Some(&ca_path)).unwrap();
        assert!(client.is_tls());
        client.send(&SignalingMessage::Ping { ts_ms: 12345 }).unwrap();
        assert_eq!(
            client.recv().unwrap(),
            SignalingMessage::Pong { ts_ms: 12345 }
        );
        client.close();
        srv.join().unwrap();

        // Untrusted self-signed cert without CA pinning MUST fail!
        let acceptor2 =
            TlsTestServerAcceptor::new_ephemeral("localhost", "DNS:localhost,IP:127.0.0.1")
                .unwrap();
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let port2 = listener2.local_addr().unwrap().port();
        let srv2 = thread::spawn(move || {
            if let Ok((sock, _)) = listener2.accept() {
                let _ = acceptor2.accept(sock);
            }
        });
        let untrusted = SignalingClient::connect_with_ca(
            &format!("wss://localhost:{}/ws", port2),
            None,
        );
        assert!(
            untrusted.is_err(),
            "wss:// MUST reject untrusted self-signed certificates"
        );
        let _ = srv2.join();
        let _ = std::fs::remove_file(&ca_path);
    }
}
