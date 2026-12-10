// SPDX-License-Identifier: GPL-3.0-or-later
//! RFC 8656 TURN client primitives and `coturn` ephemeral REST credential minter
//! (`draft-uberti-behave-turn-rest-00`).

use crate::crypto::{base64_encode, hmac_sha1, md5};
use crate::stun_ice::{
    decode_xor_addr, encode_xor_addr, StunMessage, ATTR_ERROR_CODE, ATTR_USERNAME,
};
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const TURN_ALLOCATE_REQUEST: u16 = 0x0003;
pub const TURN_ALLOCATE_RESPONSE: u16 = 0x0103;
pub const TURN_ALLOCATE_ERROR: u16 = 0x0113;
pub const TURN_CREATE_PERMISSION_REQUEST: u16 = 0x0008;
pub const TURN_CREATE_PERMISSION_RESPONSE: u16 = 0x0108;
pub const TURN_SEND_INDICATION: u16 = 0x0016;
pub const TURN_DATA_INDICATION: u16 = 0x0017;

pub const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
pub const ATTR_DATA: u16 = 0x0013;
pub const ATTR_REALM: u16 = 0x0014;
pub const ATTR_NONCE: u16 = 0x0015;
pub const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
pub const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;

/// Ephemeral TURN REST credentials compatible with `coturn` (`use-auth-secret`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EphemeralTurnCredentials {
    pub username: String,
    pub credential: String,
    pub expires_at_unix: u64,
}

/// Mint time-limited HMAC-SHA1 TURN credentials for `coturn`.
pub fn mint_coturn_credentials(
    static_auth_secret: &str,
    session_identity: &str,
    ttl_seconds: u64,
) -> EphemeralTurnCredentials {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let expires_at_unix = now.saturating_add(ttl_seconds.max(60));
    let username = format!("{}:{}", expires_at_unix, session_identity);
    let mac = hmac_sha1(static_auth_secret.as_bytes(), username.as_bytes());
    let credential = base64_encode(&mac);
    EphemeralTurnCredentials {
        username,
        credential,
        expires_at_unix,
    }
}

/// Compute RFC 5389 §15.4 long-term credential key: `MD5(username ":" realm ":" password)`.
pub fn turn_long_term_key(username: &str, realm: &str, password: &str) -> [u8; 16] {
    let material = format!("{}:{}:{}", username, realm, password);
    md5(material.as_bytes())
}

/// Active TURN UDP relay allocation.
#[derive(Debug, Clone)]
pub struct TurnAllocation {
    pub server_addr: SocketAddr,
    pub relayed_addr: SocketAddr,
    pub username: String,
    pub realm: String,
    pub nonce: String,
    pub key: [u8; 16],
}

impl TurnAllocation {
    /// Perform RFC 8656 TURN Allocate handshake (initial 401 challenge + authenticated retry).
    pub fn allocate(
        socket: &UdpSocket,
        server_addr: SocketAddr,
        username: &str,
        password: &str,
    ) -> Result<Self, String> {
        let prev_timeout = socket.read_timeout().ok().flatten();
        let _ = socket.set_read_timeout(Some(Duration::from_millis(1200)));

        // Step 1: unauthenticated Allocate to obtain REALM and NONCE (401 Unauthorized)
        let mut init_req = StunMessage::new(TURN_ALLOCATE_REQUEST);
        init_req.add_attr(ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0]); // UDP=17
        let init_bytes = init_req.encode(None, false);
        socket
            .send_to(&init_bytes, server_addr)
            .map_err(|e| format!("TURN send failed: {}", e))?;

        let mut buf = [0u8; 2048];
        let (n, _) = socket
            .recv_from(&mut buf)
            .map_err(|e| format!("TURN initial allocate timeout: {}", e))?;
        let resp1 = StunMessage::parse(&buf[..n]).ok_or("invalid STUN/TURN response")?;

        let (realm, nonce) = if resp1.msg_type == TURN_ALLOCATE_ERROR {
            let r = resp1
                .get_attr(ATTR_REALM)
                .and_then(|b| std::str::from_utf8(b).ok())
                .ok_or("TURN 401 missing REALM")?
                .to_string();
            let nc = resp1
                .get_attr(ATTR_NONCE)
                .and_then(|b| std::str::from_utf8(b).ok())
                .ok_or("TURN 401 missing NONCE")?
                .to_string();
            (r, nc)
        } else if resp1.msg_type == TURN_ALLOCATE_RESPONSE {
            // Relay server permitted allocation without challenge (e.g., local test relay)
            let rel = resp1
                .get_attr(ATTR_XOR_RELAYED_ADDRESS)
                .and_then(|v| decode_xor_addr(v, &resp1.tx_id))
                .ok_or("TURN Allocate response missing XOR-RELAYED-ADDRESS")?;
            let _ = socket.set_read_timeout(prev_timeout);
            return Ok(Self {
                server_addr,
                relayed_addr: rel,
                username: username.to_string(),
                realm: String::new(),
                nonce: String::new(),
                key: turn_long_term_key(username, "", password),
            });
        } else {
            let _ = socket.set_read_timeout(prev_timeout);
            return Err(format!("unexpected TURN response 0x{:04x}", resp1.msg_type));
        };

        // Step 2: authenticated Allocate with USERNAME, REALM, NONCE, MESSAGE-INTEGRITY
        let key = turn_long_term_key(username, &realm, password);
        let mut auth_req = StunMessage::new(TURN_ALLOCATE_REQUEST);
        auth_req.add_attr(ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0]);
        auth_req.add_attr(ATTR_USERNAME, username.as_bytes().to_vec());
        auth_req.add_attr(ATTR_REALM, realm.as_bytes().to_vec());
        auth_req.add_attr(ATTR_NONCE, nonce.as_bytes().to_vec());
        let auth_bytes = auth_req.encode(Some(&key), false);
        socket
            .send_to(&auth_bytes, server_addr)
            .map_err(|e| format!("TURN auth send failed: {}", e))?;

        let (n2, _) = socket
            .recv_from(&mut buf)
            .map_err(|e| format!("TURN auth allocate timeout: {}", e))?;
        let _ = socket.set_read_timeout(prev_timeout);

        let resp2 = StunMessage::parse(&buf[..n2]).ok_or("invalid TURN auth response")?;
        if resp2.msg_type != TURN_ALLOCATE_RESPONSE {
            let err_hint = resp2
                .get_attr(ATTR_ERROR_CODE)
                .map(|b| format!("{:?}", b))
                .unwrap_or_default();
            return Err(format!(
                "TURN Allocate rejected (0x{:04x}) {}",
                resp2.msg_type, err_hint
            ));
        }
        let relayed_addr = resp2
            .get_attr(ATTR_XOR_RELAYED_ADDRESS)
            .and_then(|v| decode_xor_addr(v, &resp2.tx_id))
            .ok_or("TURN Allocate missing XOR-RELAYED-ADDRESS")?;

        Ok(Self {
            server_addr,
            relayed_addr,
            username: username.to_string(),
            realm,
            nonce,
            key,
        })
    }

    /// Install a TURN permission so packets from `peer_addr` are relayed back to us.
    pub fn create_permission(&self, socket: &UdpSocket, peer_addr: SocketAddr) -> Result<(), String> {
        let mut req = StunMessage::new(TURN_CREATE_PERMISSION_REQUEST);
        let tx = req.tx_id;
        req.add_attr(ATTR_XOR_PEER_ADDRESS, encode_xor_addr(peer_addr, &tx));
        if !self.username.is_empty() {
            req.add_attr(ATTR_USERNAME, self.username.as_bytes().to_vec());
        }
        if !self.realm.is_empty() {
            req.add_attr(ATTR_REALM, self.realm.as_bytes().to_vec());
        }
        if !self.nonce.is_empty() {
            req.add_attr(ATTR_NONCE, self.nonce.as_bytes().to_vec());
        }
        let bytes = req.encode(if self.realm.is_empty() { None } else { Some(&self.key) }, false);
        socket
            .send_to(&bytes, self.server_addr)
            .map_err(|e| format!("TURN CreatePermission send failed: {}", e))?;
        Ok(())
    }

    /// Wrap an opaque DTLS/SRTP/STUN payload inside a TURN Send Indication for `peer_addr`.
    pub fn wrap_send_indication(peer_addr: SocketAddr, payload: &[u8]) -> Vec<u8> {
        let mut ind = StunMessage::new(TURN_SEND_INDICATION);
        let tx = ind.tx_id;
        ind.add_attr(ATTR_XOR_PEER_ADDRESS, encode_xor_addr(peer_addr, &tx));
        ind.add_attr(ATTR_DATA, payload.to_vec());
        ind.encode(None, false)
    }

    /// Unwrap an incoming TURN Data Indication into `(peer_addr, inner_payload)`.
    pub fn unwrap_data_indication(raw: &[u8]) -> Option<(SocketAddr, Vec<u8>)> {
        let msg = StunMessage::parse(raw)?;
        if msg.msg_type != TURN_DATA_INDICATION {
            return None;
        }
        let peer = decode_xor_addr(msg.get_attr(ATTR_XOR_PEER_ADDRESS)?, &msg.tx_id)?;
        let data = msg.get_attr(ATTR_DATA)?.to_vec();
        Some((peer, data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coturn_ephemeral_credentials_and_indication_framing() {
        let creds = mint_coturn_credentials("my-shared-secret", "sess-42", 3600);
        assert!(creds.username.ends_with(":sess-42"));
        assert!(!creds.credential.is_empty());

        let peer: SocketAddr = "192.0.2.50:49152".parse().unwrap();
        let send_wire = TurnAllocation::wrap_send_indication(peer, b"encrypted-srtp-bytes");
        let mut parsed = StunMessage::parse(&send_wire).unwrap();
        assert_eq!(parsed.msg_type, TURN_SEND_INDICATION);
        // Re-tag as Data Indication to verify symmetrical unwrap
        parsed.msg_type = TURN_DATA_INDICATION;
        let data_wire = parsed.encode(None, false);
        let (from, payload) = TurnAllocation::unwrap_data_indication(&data_wire).unwrap();
        assert_eq!(from, peer);
        assert_eq!(payload, b"encrypted-srtp-bytes");
    }
}
