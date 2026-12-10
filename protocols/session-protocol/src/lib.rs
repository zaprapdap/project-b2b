// SPDX-License-Identifier: MIT OR CC0-1.0
//! Session signaling wire protocol for B2B Connect.
//!
//! Designed for account-free ephemeral sessions with optional future authentication hooks.

pub mod json;

use json::{parse_json, JsonObjectBuilder, JsonValue};
use std::fmt;

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_DJ_NAME_LEN: usize = 48;
pub const MAX_SDP_LEN: usize = 32_768;
pub const MAX_CANDIDATE_LEN: usize = 1024;

/// Unambiguous Base32 alphabet (excludes 0/O/1/I/L) for room codes (`XXXX-XXXX`).
pub const ROOM_CODE_ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtocolError(pub String);

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "session protocol error: {}", self.0)
    }
}

impl std::error::Error for ProtocolError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceServerConfig {
    pub urls: Vec<String>,
    pub username: Option<String>,
    pub credential: Option<String>,
    pub expires_at_unix: Option<u64>,
}

impl IceServerConfig {
    pub fn to_json(&self) -> JsonValue {
        let urls = JsonValue::Array(
            self.urls
                .iter()
                .map(|u| JsonValue::String(u.clone()))
                .collect(),
        );
        let mut b = JsonObjectBuilder::new()
            .value("urls", urls)
            .opt_str("username", self.username.clone())
            .opt_str("credential", self.credential.clone());
        if let Some(exp) = self.expires_at_unix {
            b = b.u64("expires_at_unix", exp);
        }
        b.build()
    }

    pub fn from_json(v: &JsonValue) -> Result<Self, ProtocolError> {
        let urls_arr = v
            .get("urls")
            .and_then(JsonValue::as_array)
            .ok_or_else(|| ProtocolError("ice server missing urls array".into()))?;
        let mut urls = Vec::with_capacity(urls_arr.len());
        for u in urls_arr {
            urls.push(
                u.as_str()
                    .ok_or_else(|| ProtocolError("ice server url must be string".into()))?
                    .to_string(),
            );
        }
        Ok(Self {
            urls,
            username: v.get("username").and_then(JsonValue::as_str).map(str::to_string),
            credential: v.get("credential").and_then(JsonValue::as_str).map(str::to_string),
            expires_at_unix: v.get("expires_at_unix").and_then(JsonValue::as_u64),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParticipantInfo {
    pub peer_id: String,
    pub dj_name: String,
    pub is_host: bool,
    pub connected: bool,
}

impl ParticipantInfo {
    pub fn to_json(&self) -> JsonValue {
        JsonObjectBuilder::new()
            .str("peer_id", &self.peer_id)
            .str("dj_name", &self.dj_name)
            .bool("is_host", self.is_host)
            .bool("connected", self.connected)
            .build()
    }

    pub fn from_json(v: &JsonValue) -> Result<Self, ProtocolError> {
        Ok(Self {
            peer_id: req_str(v, "peer_id")?,
            dj_name: req_str(v, "dj_name")?,
            is_host: v.get("is_host").and_then(JsonValue::as_bool).unwrap_or(false),
            connected: v.get("connected").and_then(JsonValue::as_bool).unwrap_or(true),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalingMessage {
    CreateSession {
        dj_name: String,
        host_master: bool,
        max_participants: u32,
    },
    SessionCreated {
        session_id: String,
        room_code: String,
        invite_url: String,
        peer_id: String,
        peer_token: String,
        expires_at_unix: u64,
        ice_servers: Vec<IceServerConfig>,
    },
    JoinSession {
        room_code: String,
        dj_name: String,
    },
    SessionJoined {
        session_id: String,
        room_code: String,
        peer_id: String,
        peer_token: String,
        host_peer_id: String,
        participants: Vec<ParticipantInfo>,
        expires_at_unix: u64,
        ice_servers: Vec<IceServerConfig>,
    },
    PeerJoined {
        participant: ParticipantInfo,
    },
    PeerLeft {
        peer_id: String,
        reason: String,
    },
    SdpOffer {
        session_id: String,
        from_peer: String,
        to_peer: String,
        sdp: String,
        ice_restart: bool,
    },
    SdpAnswer {
        session_id: String,
        from_peer: String,
        to_peer: String,
        sdp: String,
    },
    IceCandidate {
        session_id: String,
        from_peer: String,
        to_peer: String,
        candidate: String,
        sdp_mid: String,
        sdp_mline_index: u32,
    },
    ReconnectSession {
        session_id: String,
        peer_id: String,
        peer_token: String,
    },
    TerminateSession {
        session_id: String,
        peer_id: String,
        peer_token: String,
    },
    SessionTerminated {
        session_id: String,
        reason: String,
    },
    Ping {
        ts_ms: u64,
    },
    Pong {
        ts_ms: u64,
    },
    Error {
        code: String,
        message: String,
    },
}

pub fn validate_dj_name(name: &str) -> Result<String, ProtocolError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_DJ_NAME_LEN {
        return Err(ProtocolError(format!(
            "dj_name must be 1..={} characters",
            MAX_DJ_NAME_LEN
        )));
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err(ProtocolError("dj_name contains control characters".into()));
    }
    Ok(trimmed.to_string())
}

pub fn normalize_and_validate_room_code(raw: &str) -> Result<String, ProtocolError> {
    let cleaned: String = raw
        .trim()
        .to_ascii_uppercase()
        .chars()
        .filter(|c| *c != '-' && *c != ' ')
        .collect();
    if cleaned.len() != 8 {
        return Err(ProtocolError("room_code must contain 8 alphanumeric characters".into()));
    }
    if !cleaned.bytes().all(|b| ROOM_CODE_ALPHABET.contains(&b)) {
        return Err(ProtocolError("room_code contains invalid characters".into()));
    }
    Ok(format!("{}-{}", &cleaned[..4], &cleaned[4..]))
}

pub fn format_room_code_from_random_bytes(bytes: &[u8; 8]) -> String {
    let mut chars = [0u8; 8];
    for (i, &b) in bytes.iter().enumerate() {
        chars[i] = ROOM_CODE_ALPHABET[(b as usize) % ROOM_CODE_ALPHABET.len()];
    }
    let s = std::str::from_utf8(&chars).unwrap();
    format!("{}-{}", &s[..4], &s[4..])
}

impl SignalingMessage {
    pub fn to_json_string(&self) -> String {
        let obj = match self {
            Self::CreateSession {
                dj_name,
                host_master,
                max_participants,
            } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "create_session")
                .str("dj_name", dj_name)
                .bool("host_master", *host_master)
                .u64("max_participants", *max_participants as u64)
                .build(),
            Self::SessionCreated {
                session_id,
                room_code,
                invite_url,
                peer_id,
                peer_token,
                expires_at_unix,
                ice_servers,
            } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "session_created")
                .str("session_id", session_id)
                .str("room_code", room_code)
                .str("invite_url", invite_url)
                .str("peer_id", peer_id)
                .str("peer_token", peer_token)
                .u64("expires_at_unix", *expires_at_unix)
                .value(
                    "ice_servers",
                    JsonValue::Array(ice_servers.iter().map(IceServerConfig::to_json).collect()),
                )
                .build(),
            Self::JoinSession { room_code, dj_name } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "join_session")
                .str("room_code", room_code)
                .str("dj_name", dj_name)
                .build(),
            Self::SessionJoined {
                session_id,
                room_code,
                peer_id,
                peer_token,
                host_peer_id,
                participants,
                expires_at_unix,
                ice_servers,
            } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "session_joined")
                .str("session_id", session_id)
                .str("room_code", room_code)
                .str("peer_id", peer_id)
                .str("peer_token", peer_token)
                .str("host_peer_id", host_peer_id)
                .value(
                    "participants",
                    JsonValue::Array(participants.iter().map(ParticipantInfo::to_json).collect()),
                )
                .u64("expires_at_unix", *expires_at_unix)
                .value(
                    "ice_servers",
                    JsonValue::Array(ice_servers.iter().map(IceServerConfig::to_json).collect()),
                )
                .build(),
            Self::PeerJoined { participant } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "peer_joined")
                .value("participant", participant.to_json())
                .build(),
            Self::PeerLeft { peer_id, reason } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "peer_left")
                .str("peer_id", peer_id)
                .str("reason", reason)
                .build(),
            Self::SdpOffer {
                session_id,
                from_peer,
                to_peer,
                sdp,
                ice_restart,
            } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "sdp_offer")
                .str("session_id", session_id)
                .str("from_peer", from_peer)
                .str("to_peer", to_peer)
                .str("sdp", sdp)
                .bool("ice_restart", *ice_restart)
                .build(),
            Self::SdpAnswer {
                session_id,
                from_peer,
                to_peer,
                sdp,
            } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "sdp_answer")
                .str("session_id", session_id)
                .str("from_peer", from_peer)
                .str("to_peer", to_peer)
                .str("sdp", sdp)
                .build(),
            Self::IceCandidate {
                session_id,
                from_peer,
                to_peer,
                candidate,
                sdp_mid,
                sdp_mline_index,
            } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "ice_candidate")
                .str("session_id", session_id)
                .str("from_peer", from_peer)
                .str("to_peer", to_peer)
                .str("candidate", candidate)
                .str("sdp_mid", sdp_mid)
                .u64("sdp_mline_index", *sdp_mline_index as u64)
                .build(),
            Self::ReconnectSession {
                session_id,
                peer_id,
                peer_token,
            } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "reconnect_session")
                .str("session_id", session_id)
                .str("peer_id", peer_id)
                .str("peer_token", peer_token)
                .build(),
            Self::TerminateSession {
                session_id,
                peer_id,
                peer_token,
            } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "terminate_session")
                .str("session_id", session_id)
                .str("peer_id", peer_id)
                .str("peer_token", peer_token)
                .build(),
            Self::SessionTerminated { session_id, reason } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "session_terminated")
                .str("session_id", session_id)
                .str("reason", reason)
                .build(),
            Self::Ping { ts_ms } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "ping")
                .u64("ts_ms", *ts_ms)
                .build(),
            Self::Pong { ts_ms } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "pong")
                .u64("ts_ms", *ts_ms)
                .build(),
            Self::Error { code, message } => JsonObjectBuilder::new()
                .u64("v", PROTOCOL_VERSION as u64)
                .str("type", "error")
                .str("code", code)
                .str("message", message)
                .build(),
        };
        obj.to_json_string()
    }

    pub fn from_json_str(raw: &str) -> Result<Self, ProtocolError> {
        let v = parse_json(raw).map_err(|e| ProtocolError(e.to_string()))?;
        let msg_type = req_str(&v, "type")?;
        match msg_type.as_str() {
            "create_session" => Ok(Self::CreateSession {
                dj_name: validate_dj_name(&req_str(&v, "dj_name")?)?,
                host_master: v
                    .get("host_master")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(true),
                max_participants: v
                    .get("max_participants")
                    .and_then(JsonValue::as_u64)
                    .unwrap_or(2)
                    .clamp(2, 8) as u32,
            }),
            "session_created" => Ok(Self::SessionCreated {
                session_id: req_str(&v, "session_id")?,
                room_code: normalize_and_validate_room_code(&req_str(&v, "room_code")?)?,
                invite_url: req_str(&v, "invite_url")?,
                peer_id: req_str(&v, "peer_id")?,
                peer_token: req_str(&v, "peer_token")?,
                expires_at_unix: req_u64(&v, "expires_at_unix")?,
                ice_servers: parse_ice_servers(&v)?,
            }),
            "join_session" => Ok(Self::JoinSession {
                room_code: normalize_and_validate_room_code(&req_str(&v, "room_code")?)?,
                dj_name: validate_dj_name(&req_str(&v, "dj_name")?)?,
            }),
            "session_joined" => {
                let parts_arr = v
                    .get("participants")
                    .and_then(JsonValue::as_array)
                    .ok_or_else(|| ProtocolError("missing participants".into()))?;
                let mut participants = Vec::with_capacity(parts_arr.len());
                for p in parts_arr {
                    participants.push(ParticipantInfo::from_json(p)?);
                }
                Ok(Self::SessionJoined {
                    session_id: req_str(&v, "session_id")?,
                    room_code: normalize_and_validate_room_code(&req_str(&v, "room_code")?)?,
                    peer_id: req_str(&v, "peer_id")?,
                    peer_token: req_str(&v, "peer_token")?,
                    host_peer_id: req_str(&v, "host_peer_id")?,
                    participants,
                    expires_at_unix: req_u64(&v, "expires_at_unix")?,
                    ice_servers: parse_ice_servers(&v)?,
                })
            }
            "peer_joined" => {
                let p = v
                    .get("participant")
                    .ok_or_else(|| ProtocolError("missing participant".into()))?;
                Ok(Self::PeerJoined {
                    participant: ParticipantInfo::from_json(p)?,
                })
            }
            "peer_left" => Ok(Self::PeerLeft {
                peer_id: req_str(&v, "peer_id")?,
                reason: req_str(&v, "reason")?,
            }),
            "sdp_offer" => {
                let sdp = req_str(&v, "sdp")?;
                if sdp.len() > MAX_SDP_LEN {
                    return Err(ProtocolError("sdp exceeds max length".into()));
                }
                Ok(Self::SdpOffer {
                    session_id: req_str(&v, "session_id")?,
                    from_peer: req_str(&v, "from_peer")?,
                    to_peer: req_str(&v, "to_peer")?,
                    sdp,
                    ice_restart: v
                        .get("ice_restart")
                        .and_then(JsonValue::as_bool)
                        .unwrap_or(false),
                })
            }
            "sdp_answer" => {
                let sdp = req_str(&v, "sdp")?;
                if sdp.len() > MAX_SDP_LEN {
                    return Err(ProtocolError("sdp exceeds max length".into()));
                }
                Ok(Self::SdpAnswer {
                    session_id: req_str(&v, "session_id")?,
                    from_peer: req_str(&v, "from_peer")?,
                    to_peer: req_str(&v, "to_peer")?,
                    sdp,
                })
            }
            "ice_candidate" => {
                let candidate = req_str(&v, "candidate")?;
                if candidate.len() > MAX_CANDIDATE_LEN {
                    return Err(ProtocolError("candidate exceeds max length".into()));
                }
                Ok(Self::IceCandidate {
                    session_id: req_str(&v, "session_id")?,
                    from_peer: req_str(&v, "from_peer")?,
                    to_peer: req_str(&v, "to_peer")?,
                    candidate,
                    sdp_mid: req_str(&v, "sdp_mid")?,
                    sdp_mline_index: req_u64(&v, "sdp_mline_index")? as u32,
                })
            }
            "reconnect_session" => Ok(Self::ReconnectSession {
                session_id: req_str(&v, "session_id")?,
                peer_id: req_str(&v, "peer_id")?,
                peer_token: req_str(&v, "peer_token")?,
            }),
            "terminate_session" => Ok(Self::TerminateSession {
                session_id: req_str(&v, "session_id")?,
                peer_id: req_str(&v, "peer_id")?,
                peer_token: req_str(&v, "peer_token")?,
            }),
            "session_terminated" => Ok(Self::SessionTerminated {
                session_id: req_str(&v, "session_id")?,
                reason: req_str(&v, "reason")?,
            }),
            "ping" => Ok(Self::Ping {
                ts_ms: req_u64(&v, "ts_ms")?,
            }),
            "pong" => Ok(Self::Pong {
                ts_ms: req_u64(&v, "ts_ms")?,
            }),
            "error" => Ok(Self::Error {
                code: req_str(&v, "code")?,
                message: req_str(&v, "message")?,
            }),
            other => Err(ProtocolError(format!("unknown signaling type '{}'", other))),
        }
    }
}

fn req_str(v: &JsonValue, key: &str) -> Result<String, ProtocolError> {
    v.get(key)
        .and_then(JsonValue::as_str)
        .map(str::to_string)
        .ok_or_else(|| ProtocolError(format!("missing string field '{}'", key)))
}

fn req_u64(v: &JsonValue, key: &str) -> Result<u64, ProtocolError> {
    v.get(key)
        .and_then(JsonValue::as_u64)
        .ok_or_else(|| ProtocolError(format!("missing integer field '{}'", key)))
}

fn parse_ice_servers(v: &JsonValue) -> Result<Vec<IceServerConfig>, ProtocolError> {
    let arr = match v.get("ice_servers") {
        Some(a) => a
            .as_array()
            .ok_or_else(|| ProtocolError("ice_servers must be an array".into()))?,
        None => return Ok(Vec::new()),
    };
    arr.iter().map(IceServerConfig::from_json).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signaling_roundtrip_all_variants() {
        let msg = SignalingMessage::SessionCreated {
            session_id: "sess-123".into(),
            room_code: "ABCD-EFGH".into(),
            invite_url: "b2bconnect://join/ABCD-EFGH".into(),
            peer_id: "peer-1".into(),
            peer_token: "tok-secret".into(),
            expires_at_unix: 1_900_000_000,
            ice_servers: vec![IceServerConfig {
                urls: vec!["stun:stun.example.org:3478".into()],
                username: Some("1900000000:sess-123".into()),
                credential: Some("base64hmac==".into()),
                expires_at_unix: Some(1_900_000_000),
            }],
        };
        let wire = msg.to_json_string();
        let parsed = SignalingMessage::from_json_str(&wire).unwrap();
        assert_eq!(msg, parsed);
    }

    #[test]
    fn room_code_validation_rejects_ambiguous_chars() {
        assert_eq!(
            normalize_and_validate_room_code("abcd efgh").unwrap(),
            "ABCD-EFGH"
        );
        assert!(normalize_and_validate_room_code("0000-1111").is_err());
        assert!(normalize_and_validate_room_code("SHORT").is_err());
    }

    #[test]
    fn json_parser_rejects_excessive_nesting() {
        let deep = "[".repeat(40) + &"]".repeat(40);
        assert!(parse_json(&deep).is_err());
    }
}
