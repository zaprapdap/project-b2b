// SPDX-License-Identifier: GPL-3.0-or-later
//! Account-free B2B session client & invite-link parser communicating over RFC 6455 WebSockets.

pub mod ws;

use b2b_session_protocol::{
    normalize_and_validate_room_code, IceServerConfig, ParticipantInfo, SignalingMessage,
};
use std::fmt;
use std::net::TcpStream;
use std::time::Duration;
use ws::{read_ws_frame, write_ws_frame, ws_client_handshake, WsFrame, OP_CLOSE, OP_PONG, OP_TEXT};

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

/// Parse a signaling URL (`ws://host:port/ws`) into `(host_port, path)`.
pub fn parse_ws_url(url: &str) -> Result<(String, String), SessionError> {
    let stripped = url
        .trim()
        .strip_prefix("ws://")
        .or_else(|| url.trim().strip_prefix("wss://"))
        .ok_or_else(|| SessionError("signaling URL must start with ws:// or wss://".into()))?;
    let (host_port, path) = match stripped.find('/') {
        Some(idx) => (&stripped[..idx], &stripped[idx..]),
        None => (stripped, "/ws"),
    };
    if host_port.is_empty() {
        return Err(SessionError("signaling URL missing host".into()));
    }
    Ok((host_port.to_string(), path.to_string()))
}

/// Live WebSocket signaling client.
pub struct SignalingClient {
    stream: TcpStream,
    url: String,
}

impl SignalingClient {
    pub fn connect(url: &str) -> Result<Self, SessionError> {
        let (host_port, path) = parse_ws_url(url)?;
        let mut stream = TcpStream::connect(&host_port)
            .map_err(|e| SessionError(format!("connect to {} failed: {}", host_port, e)))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|e| SessionError(e.to_string()))?;
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|e| SessionError(e.to_string()))?;
        ws_client_handshake(&mut stream, &host_port, &path)
            .map_err(|e| SessionError(e.to_string()))?;
        Ok(Self {
            stream,
            url: url.to_string(),
        })
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> Result<(), SessionError> {
        self.stream
            .set_read_timeout(timeout)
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

    /// Receive the next signaling message, automatically replying to RFC 6455 Ping frames.
    pub fn recv(&mut self) -> Result<SignalingMessage, SessionError> {
        loop {
            match read_ws_frame(&mut self.stream, false) {
                Ok(WsFrame::Text(txt)) => {
                    return SignalingMessage::from_json_str(&txt)
                        .map_err(|e| SessionError(e.to_string()));
                }
                Ok(WsFrame::Ping(data)) => {
                    let _ = write_ws_frame(&mut self.stream, OP_PONG, &data, true);
                }
                Ok(WsFrame::Pong(_)) => continue,
                Ok(WsFrame::Close) => {
                    return Err(SessionError("signaling server closed connection".into()));
                }
                Err(e) => return Err(SessionError(e.to_string())),
            }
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
}
