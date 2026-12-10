// SPDX-License-Identifier: GPL-3.0-or-later
//! RFC 8656 TURN client primitives and `coturn` ephemeral REST credential minter
//! (`draft-uberti-behave-turn-rest-00`).
//!
//! Enforces strict server source-address & transaction-ID matching, `MESSAGE-INTEGRITY`
//! verification, `438 Stale Nonce` recovery, and periodic allocation & permission refresh.

use crate::crypto::{base64_encode, hmac_sha1, md5, CryptoError};
use crate::stun_ice::{
    decode_xor_addr, encode_xor_addr, StunMessage, ATTR_ERROR_CODE, ATTR_MESSAGE_INTEGRITY,
    ATTR_USERNAME,
};
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const TURN_ALLOCATE_REQUEST: u16 = 0x0003;
pub const TURN_ALLOCATE_RESPONSE: u16 = 0x0103;
pub const TURN_ALLOCATE_ERROR: u16 = 0x0113;
pub const TURN_REFRESH_REQUEST: u16 = 0x0004;
pub const TURN_REFRESH_RESPONSE: u16 = 0x0104;
pub const TURN_REFRESH_ERROR: u16 = 0x0114;
pub const TURN_CREATE_PERMISSION_REQUEST: u16 = 0x0008;
pub const TURN_CREATE_PERMISSION_RESPONSE: u16 = 0x0108;
pub const TURN_CREATE_PERMISSION_ERROR: u16 = 0x0118;
pub const TURN_SEND_INDICATION: u16 = 0x0016;
pub const TURN_DATA_INDICATION: u16 = 0x0017;

pub const ATTR_LIFETIME: u16 = 0x000D;
pub const ATTR_XOR_PEER_ADDRESS: u16 = 0x0012;
pub const ATTR_DATA: u16 = 0x0013;
pub const ATTR_REALM: u16 = 0x0014;
pub const ATTR_NONCE: u16 = 0x0015;
pub const ATTR_XOR_RELAYED_ADDRESS: u16 = 0x0016;
pub const ATTR_REQUESTED_TRANSPORT: u16 = 0x0019;

/// Parse RFC 5389 §15.6 ERROR-CODE numeric value (e.g. 401, 438).
pub fn parse_stun_error_code(msg: &StunMessage) -> Option<u16> {
    let val = msg.get_attr(ATTR_ERROR_CODE)?;
    if val.len() < 4 {
        return None;
    }
    let class = (val[2] & 0x07) as u16;
    let number = val[3] as u16;
    Some(class * 100 + number)
}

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
) -> Result<EphemeralTurnCredentials, CryptoError> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let expires_at_unix = now.saturating_add(ttl_seconds.max(60));
    let username = format!("{}:{}", expires_at_unix, session_identity);
    let mac = hmac_sha1(static_auth_secret.as_bytes(), username.as_bytes())?;
    let credential = base64_encode(&mac);
    Ok(EphemeralTurnCredentials {
        username,
        credential,
        expires_at_unix,
    })
}

/// Compute RFC 5389 §15.4 long-term credential key: `MD5(username ":" realm ":" password)`.
pub fn turn_long_term_key(
    username: &str,
    realm: &str,
    password: &str,
) -> Result<[u8; 16], CryptoError> {
    let material = format!("{}:{}:{}", username, realm, password);
    md5(material.as_bytes())
}

fn recv_matching_turn_response(
    socket: &UdpSocket,
    server_addr: SocketAddr,
    expected_tx_id: [u8; 12],
    timeout: Duration,
) -> Result<(StunMessage, Vec<u8>), String> {
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 2048];
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(format!("TURN response timeout from {}", server_addr));
        }
        let rem = deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(150));
        let _ = socket.set_read_timeout(Some(rem));
        match socket.recv_from(&mut buf) {
            Ok((n, src)) => {
                if src != server_addr {
                    // Reject packets not originating from the configured TURN server
                    continue;
                }
                if let Some(msg) = StunMessage::parse(&buf[..n]) {
                    if msg.tx_id == expected_tx_id {
                        return Ok((msg, buf[..n].to_vec()));
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                        | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                continue;
            }
            Err(e) => return Err(format!("TURN recv failed: {}", e)),
        }
    }
}

/// Active TURN UDP relay allocation with refresh & permission lifecycle state.
#[derive(Debug, Clone)]
pub struct TurnAllocation {
    pub server_addr: SocketAddr,
    pub relayed_addr: SocketAddr,
    pub username: String,
    pub realm: String,
    pub nonce: String,
    pub key: [u8; 16],
    pub lifetime_secs: u32,
    pub last_refresh_at: Instant,
    pub last_permission_refresh_at: Instant,
    permitted_peers: Vec<SocketAddr>,
}

impl TurnAllocation {
    /// Perform RFC 8656 TURN Allocate handshake (initial 401 challenge + authenticated retry + 438 Stale Nonce retry).
    pub fn allocate(
        socket: &UdpSocket,
        server_addr: SocketAddr,
        username: &str,
        password: &str,
    ) -> Result<Self, String> {
        let prev_timeout = socket.read_timeout().ok().flatten();
        let timeout = Duration::from_millis(1200);

        // Step 1: unauthenticated Allocate to obtain REALM and NONCE (401 Unauthorized)
        let mut init_req = StunMessage::new(TURN_ALLOCATE_REQUEST);
        let init_tx = init_req.tx_id;
        init_req.add_attr(ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0]); // UDP=17
        let init_bytes = init_req
            .try_encode(None, false)
            .map_err(|e| format!("TURN encode failed: {}", e))?;
        socket
            .send_to(&init_bytes, server_addr)
            .map_err(|e| format!("TURN send failed: {}", e))?;

        let (resp1, _) = match recv_matching_turn_response(socket, server_addr, init_tx, timeout) {
            Ok(v) => v,
            Err(e) => {
                let _ = socket.set_read_timeout(prev_timeout);
                return Err(e);
            }
        };

        let now = Instant::now();
        let (realm, mut nonce) = if resp1.msg_type == TURN_ALLOCATE_ERROR {
            let r = resp1
                .get_attr(ATTR_REALM)
                .and_then(|b| std::str::from_utf8(b).ok())
                .ok_or_else(|| {
                    let _ = socket.set_read_timeout(prev_timeout);
                    "TURN 401 missing REALM".to_string()
                })?
                .to_string();
            let nc = resp1
                .get_attr(ATTR_NONCE)
                .and_then(|b| std::str::from_utf8(b).ok())
                .ok_or_else(|| {
                    let _ = socket.set_read_timeout(prev_timeout);
                    "TURN 401 missing NONCE".to_string()
                })?
                .to_string();
            (r, nc)
        } else if resp1.msg_type == TURN_ALLOCATE_RESPONSE {
            let rel = resp1
                .get_attr(ATTR_XOR_RELAYED_ADDRESS)
                .and_then(|v| decode_xor_addr(v, &resp1.tx_id))
                .ok_or_else(|| {
                    let _ = socket.set_read_timeout(prev_timeout);
                    "TURN Allocate response missing XOR-RELAYED-ADDRESS".to_string()
                })?;
            let lifetime_secs = resp1
                .get_attr(ATTR_LIFETIME)
                .filter(|b| b.len() >= 4)
                .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
                .unwrap_or(600);
            let _ = socket.set_read_timeout(prev_timeout);
            let key = turn_long_term_key(username, "", password).map_err(|e| e.to_string())?;
            return Ok(Self {
                server_addr,
                relayed_addr: rel,
                username: username.to_string(),
                realm: String::new(),
                nonce: String::new(),
                key,
                lifetime_secs,
                last_refresh_at: now,
                last_permission_refresh_at: now,
                permitted_peers: Vec::new(),
            });
        } else {
            let _ = socket.set_read_timeout(prev_timeout);
            return Err(format!("unexpected TURN response 0x{:04x}", resp1.msg_type));
        };

        // Step 2: authenticated Allocate (retry once on 438 Stale Nonce)
        let key = turn_long_term_key(username, &realm, password).map_err(|e| {
            let _ = socket.set_read_timeout(prev_timeout);
            e.to_string()
        })?;

        for attempt in 0..2 {
            let mut auth_req = StunMessage::new(TURN_ALLOCATE_REQUEST);
            let auth_tx = auth_req.tx_id;
            auth_req.add_attr(ATTR_REQUESTED_TRANSPORT, vec![17, 0, 0, 0]);
            auth_req.add_attr(ATTR_USERNAME, username.as_bytes().to_vec());
            auth_req.add_attr(ATTR_REALM, realm.as_bytes().to_vec());
            auth_req.add_attr(ATTR_NONCE, nonce.as_bytes().to_vec());
            let auth_bytes = auth_req
                .try_encode(Some(&key), false)
                .map_err(|e| format!("TURN auth encode failed: {}", e))?;
            socket
                .send_to(&auth_bytes, server_addr)
                .map_err(|e| format!("TURN auth send failed: {}", e))?;

            let (resp2, raw2) =
                match recv_matching_turn_response(socket, server_addr, auth_tx, timeout) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = socket.set_read_timeout(prev_timeout);
                        return Err(e);
                    }
                };

            if resp2.msg_type == TURN_ALLOCATE_ERROR
                && parse_stun_error_code(&resp2) == Some(438)
                && attempt == 0
            {
                if let Some(new_nonce) = resp2
                    .get_attr(ATTR_NONCE)
                    .and_then(|b| std::str::from_utf8(b).ok())
                {
                    nonce = new_nonce.to_string();
                    continue;
                }
            }

            let _ = socket.set_read_timeout(prev_timeout);

            if resp2.msg_type != TURN_ALLOCATE_RESPONSE {
                let code = parse_stun_error_code(&resp2).unwrap_or(0);
                return Err(format!(
                    "TURN Allocate rejected (0x{:04x}, error={})",
                    resp2.msg_type, code
                ));
            }
            if resp2.get_attr(ATTR_MESSAGE_INTEGRITY).is_some()
                && !StunMessage::verify_integrity(&raw2, &key)
            {
                return Err("TURN Allocate response failed MESSAGE-INTEGRITY check".into());
            }
            let relayed_addr = resp2
                .get_attr(ATTR_XOR_RELAYED_ADDRESS)
                .and_then(|v| decode_xor_addr(v, &resp2.tx_id))
                .ok_or("TURN Allocate missing XOR-RELAYED-ADDRESS")?;
            let lifetime_secs = resp2
                .get_attr(ATTR_LIFETIME)
                .filter(|b| b.len() >= 4)
                .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
                .unwrap_or(600);

            return Ok(Self {
                server_addr,
                relayed_addr,
                username: username.to_string(),
                realm,
                nonce,
                key,
                lifetime_secs,
                last_refresh_at: Instant::now(),
                last_permission_refresh_at: Instant::now(),
                permitted_peers: Vec::new(),
            });
        }

        let _ = socket.set_read_timeout(prev_timeout);
        Err("TURN Allocate failed after stale-nonce retry".into())
    }

    fn build_authenticated_request(&self, msg_type: u16, extra_attrs: &[(u16, Vec<u8>)]) -> Result<(Vec<u8>, [u8; 12]), String> {
        let mut req = StunMessage::new(msg_type);
        let tx = req.tx_id;
        for (k, v) in extra_attrs {
            req.add_attr(*k, v.clone());
        }
        if !self.username.is_empty() {
            req.add_attr(ATTR_USERNAME, self.username.as_bytes().to_vec());
        }
        if !self.realm.is_empty() {
            req.add_attr(ATTR_REALM, self.realm.as_bytes().to_vec());
        }
        if !self.nonce.is_empty() {
            req.add_attr(ATTR_NONCE, self.nonce.as_bytes().to_vec());
        }
        let key_opt = if self.realm.is_empty() {
            None
        } else {
            Some(self.key.as_slice())
        };
        let bytes = req
            .try_encode(key_opt, false)
            .map_err(|e| format!("TURN encode failed: {}", e))?;
        Ok((bytes, tx))
    }

    /// Install a TURN permission so packets from `peer_addr` are relayed back to us.
    pub fn create_permission(
        &mut self,
        socket: &UdpSocket,
        peer_addr: SocketAddr,
    ) -> Result<(), String> {
        if !self.permitted_peers.contains(&peer_addr) {
            self.permitted_peers.push(peer_addr);
        }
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
        let key_opt = if self.realm.is_empty() {
            None
        } else {
            Some(self.key.as_slice())
        };
        let bytes = req
            .try_encode(key_opt, false)
            .map_err(|e| format!("TURN CreatePermission encode failed: {}", e))?;
        socket
            .send_to(&bytes, self.server_addr)
            .map_err(|e| format!("TURN CreatePermission send failed: {}", e))?;
        Ok(())
    }

    /// Re-send CreatePermission for all known peer addresses (call every ~4 minutes per RFC 8656).
    pub fn refresh_permissions(&mut self, socket: &UdpSocket) -> Result<(), String> {
        let peers = self.permitted_peers.clone();
        for peer in peers {
            let _ = self.create_permission(socket, peer);
        }
        self.last_permission_refresh_at = Instant::now();
        Ok(())
    }

    /// Send a non-blocking TURN Refresh request (call every ~8 minutes for default 10-minute allocations).
    pub fn send_refresh(&mut self, socket: &UdpSocket, lifetime_secs: u32) -> Result<[u8; 12], String> {
        let (bytes, tx) = self.build_authenticated_request(
            TURN_REFRESH_REQUEST,
            &[(ATTR_LIFETIME, lifetime_secs.to_be_bytes().to_vec())],
        )?;
        socket
            .send_to(&bytes, self.server_addr)
            .map_err(|e| format!("TURN Refresh send failed: {}", e))?;
        self.last_refresh_at = Instant::now();
        Ok(tx)
    }

    /// Blocking TURN Refresh round-trip (with automatic `438 Stale Nonce` retry).
    pub fn refresh(&mut self, socket: &UdpSocket, lifetime_secs: u32) -> Result<u32, String> {
        let prev_timeout = socket.read_timeout().ok().flatten();
        let timeout = Duration::from_millis(1200);
        for attempt in 0..2 {
            let tx = self.send_refresh(socket, lifetime_secs)?;
            let (resp, raw) = match recv_matching_turn_response(socket, self.server_addr, tx, timeout) {
                Ok(v) => v,
                Err(e) => {
                    let _ = socket.set_read_timeout(prev_timeout);
                    return Err(e);
                }
            };
            if resp.msg_type == TURN_REFRESH_ERROR
                && parse_stun_error_code(&resp) == Some(438)
                && attempt == 0
            {
                if let Some(new_nonce) = resp
                    .get_attr(ATTR_NONCE)
                    .and_then(|b| std::str::from_utf8(b).ok())
                {
                    self.nonce = new_nonce.to_string();
                    continue;
                }
            }
            let _ = socket.set_read_timeout(prev_timeout);
            if resp.msg_type != TURN_REFRESH_RESPONSE {
                return Err(format!(
                    "TURN Refresh rejected (0x{:04x}, error={})",
                    resp.msg_type,
                    parse_stun_error_code(&resp).unwrap_or(0)
                ));
            }
            if !self.realm.is_empty()
                && resp.get_attr(ATTR_MESSAGE_INTEGRITY).is_some()
                && !StunMessage::verify_integrity(&raw, &self.key)
            {
                return Err("TURN Refresh response failed MESSAGE-INTEGRITY check".into());
            }
            let granted = resp
                .get_attr(ATTR_LIFETIME)
                .filter(|b| b.len() >= 4)
                .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
                .unwrap_or(lifetime_secs);
            self.lifetime_secs = granted;
            self.last_refresh_at = Instant::now();
            return Ok(granted);
        }
        let _ = socket.set_read_timeout(prev_timeout);
        Err("TURN Refresh failed after stale-nonce retry".into())
    }

    /// Process asynchronous Refresh / CreatePermission responses on the non-blocking media socket.
    /// Automatically updates `self.nonce` on `438 Stale Nonce` and re-sends the refresh/permissions.
    pub fn handle_server_control_packet(
        &mut self,
        raw: &[u8],
        src: SocketAddr,
        socket: &UdpSocket,
    ) -> bool {
        if src != self.server_addr {
            return false;
        }
        let Some(msg) = StunMessage::parse(raw) else {
            return false;
        };
        match msg.msg_type {
            TURN_REFRESH_RESPONSE => {
                if let Some(b) = msg.get_attr(ATTR_LIFETIME).filter(|b| b.len() >= 4) {
                    self.lifetime_secs = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
                }
                true
            }
            TURN_CREATE_PERMISSION_RESPONSE => true,
            TURN_REFRESH_ERROR | TURN_CREATE_PERMISSION_ERROR => {
                if parse_stun_error_code(&msg) == Some(438) {
                    if let Some(new_nonce) = msg
                        .get_attr(ATTR_NONCE)
                        .and_then(|b| std::str::from_utf8(b).ok())
                    {
                        self.nonce = new_nonce.to_string();
                        if msg.msg_type == TURN_REFRESH_ERROR {
                            let _ = self.send_refresh(socket, self.lifetime_secs.max(600));
                        } else {
                            let _ = self.refresh_permissions(socket);
                        }
                    }
                }
                true
            }
            _ => false,
        }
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
    use std::thread;

    #[test]
    fn coturn_ephemeral_credentials_and_indication_framing() {
        let creds = mint_coturn_credentials("my-shared-secret", "sess-42", 3600).unwrap();
        assert!(creds.username.ends_with(":sess-42"));
        assert!(!creds.credential.is_empty());

        let peer: SocketAddr = "192.0.2.50:49152".parse().unwrap();
        let send_wire = TurnAllocation::wrap_send_indication(peer, b"encrypted-srtp-bytes");
        let mut parsed = StunMessage::parse(&send_wire).unwrap();
        assert_eq!(parsed.msg_type, TURN_SEND_INDICATION);
        parsed.msg_type = TURN_DATA_INDICATION;
        let data_wire = parsed.encode(None, false);
        let (from, payload) = TurnAllocation::unwrap_data_indication(&data_wire).unwrap();
        assert_eq!(from, peer);
        assert_eq!(payload, b"encrypted-srtp-bytes");
    }

    #[test]
    fn turn_allocate_handles_401_and_438_stale_nonce_and_refresh() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let server_addr = server.local_addr().unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();

        let srv = thread::spawn(move || {
            let mut buf = [0u8; 2048];
            let key = turn_long_term_key("dj1", "b2b.local", "secret").unwrap();

            // 1. Initial unauthenticated Allocate -> 401 with nonce1
            let (n, src) = server.recv_from(&mut buf).unwrap();
            let req1 = StunMessage::parse(&buf[..n]).unwrap();
            let mut err401 = StunMessage::with_tx_id(TURN_ALLOCATE_ERROR, req1.tx_id);
            err401.add_attr(ATTR_ERROR_CODE, vec![0, 0, 4, 1]); // 401
            err401.add_attr(ATTR_REALM, b"b2b.local".to_vec());
            err401.add_attr(ATTR_NONCE, b"stale-nonce".to_vec());
            server.send_to(&err401.encode(None, false), src).unwrap();

            // 2. Authenticated Allocate with stale-nonce -> 438 Stale Nonce with fresh-nonce
            let (n, src) = server.recv_from(&mut buf).unwrap();
            assert!(StunMessage::verify_integrity(&buf[..n], &key));
            let req2 = StunMessage::parse(&buf[..n]).unwrap();
            let mut err438 = StunMessage::with_tx_id(TURN_ALLOCATE_ERROR, req2.tx_id);
            err438.add_attr(ATTR_ERROR_CODE, vec![0, 0, 4, 38]); // 438
            err438.add_attr(ATTR_REALM, b"b2b.local".to_vec());
            err438.add_attr(ATTR_NONCE, b"fresh-nonce".to_vec());
            server.send_to(&err438.encode(None, false), src).unwrap();

            // 3. Retried Allocate with fresh-nonce -> 200 OK Allocate Response
            let (n, src) = server.recv_from(&mut buf).unwrap();
            assert!(StunMessage::verify_integrity(&buf[..n], &key));
            let req3 = StunMessage::parse(&buf[..n]).unwrap();
            assert_eq!(req3.get_attr(ATTR_NONCE), Some(b"fresh-nonce".as_slice()));
            let mut ok = StunMessage::with_tx_id(TURN_ALLOCATE_RESPONSE, req3.tx_id);
            ok.add_attr(
                ATTR_XOR_RELAYED_ADDRESS,
                encode_xor_addr("198.51.100.42:60000".parse().unwrap(), &req3.tx_id),
            );
            ok.add_attr(ATTR_LIFETIME, 600u32.to_be_bytes().to_vec());
            server.send_to(&ok.encode(Some(&key), false), src).unwrap();

            // 4. Refresh Request -> Refresh Response (600s)
            let (n, src) = server.recv_from(&mut buf).unwrap();
            assert!(StunMessage::verify_integrity(&buf[..n], &key));
            let req4 = StunMessage::parse(&buf[..n]).unwrap();
            assert_eq!(req4.msg_type, TURN_REFRESH_REQUEST);
            let mut rok = StunMessage::with_tx_id(TURN_REFRESH_RESPONSE, req4.tx_id);
            rok.add_attr(ATTR_LIFETIME, 600u32.to_be_bytes().to_vec());
            server.send_to(&rok.encode(Some(&key), false), src).unwrap();
        });

        let mut alloc = TurnAllocation::allocate(&client, server_addr, "dj1", "secret").unwrap();
        assert_eq!(alloc.relayed_addr, "198.51.100.42:60000".parse().unwrap());
        assert_eq!(alloc.nonce, "fresh-nonce");
        assert_eq!(alloc.refresh(&client, 600).unwrap(), 600);
        srv.join().unwrap();
    }
}
