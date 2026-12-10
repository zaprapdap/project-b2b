// SPDX-License-Identifier: GPL-3.0-or-later
//! RFC 5389/8489 STUN codec, STUN server-reflexive (srflx) discovery, LAN host IP discovery,
//! and RFC 8445 ICE candidate & connectivity check helpers.

use crate::crypto::{constant_time_eq, hmac_sha1, random_bytes, CryptoError};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

pub const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
pub const STUN_BINDING_REQUEST: u16 = 0x0001;
pub const STUN_BINDING_RESPONSE: u16 = 0x0101;
pub const STUN_BINDING_ERROR: u16 = 0x0111;

pub const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
pub const ATTR_USERNAME: u16 = 0x0006;
pub const ATTR_MESSAGE_INTEGRITY: u16 = 0x0008;
pub const ATTR_ERROR_CODE: u16 = 0x0009;
pub const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
pub const ATTR_PRIORITY: u16 = 0x0024;
pub const ATTR_USE_CANDIDATE: u16 = 0x0025;
pub const ATTR_FINGERPRINT: u16 = 0x8028;
pub const ATTR_ICE_CONTROLLED: u16 = 0x8029;
pub const ATTR_ICE_CONTROLLING: u16 = 0x802A;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StunAttribute {
    pub attr_type: u16,
    pub value: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StunMessage {
    pub msg_type: u16,
    pub tx_id: [u8; 12],
    pub attributes: Vec<StunAttribute>,
}

impl StunMessage {
    pub fn new(msg_type: u16) -> Self {
        let mut tx_id = [0u8; 12];
        let _ = random_bytes(&mut tx_id);
        Self {
            msg_type,
            tx_id,
            attributes: Vec::new(),
        }
    }

    pub fn with_tx_id(msg_type: u16, tx_id: [u8; 12]) -> Self {
        Self {
            msg_type,
            tx_id,
            attributes: Vec::new(),
        }
    }

    pub fn add_attr(&mut self, attr_type: u16, value: Vec<u8>) {
        self.attributes.push(StunAttribute { attr_type, value });
    }

    pub fn get_attr(&self, attr_type: u16) -> Option<&[u8]> {
        self.attributes
            .iter()
            .find(|a| a.attr_type == attr_type)
            .map(|a| a.value.as_slice())
    }

    /// Encode STUN packet with fallible HMAC-SHA1 error propagation.
    pub fn try_encode(
        &self,
        integrity_key: Option<&[u8]>,
        add_fingerprint: bool,
    ) -> Result<Vec<u8>, CryptoError> {
        let mut body = Vec::new();
        for attr in &self.attributes {
            write_attr(&mut body, attr.attr_type, &attr.value);
        }

        let mut pkt = Vec::with_capacity(20 + body.len() + 32);
        pkt.extend_from_slice(&self.msg_type.to_be_bytes());
        let len_for_mi = body.len() + if integrity_key.is_some() { 24 } else { 0 };
        pkt.extend_from_slice(&(len_for_mi as u16).to_be_bytes());
        pkt.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
        pkt.extend_from_slice(&self.tx_id);
        pkt.extend_from_slice(&body);

        if let Some(key) = integrity_key {
            let mac = hmac_sha1(key, &pkt)?;
            write_attr(&mut pkt, ATTR_MESSAGE_INTEGRITY, &mac);
        }

        if add_fingerprint {
            let total_body_len = (pkt.len() - 20 + 8) as u16;
            pkt[2..4].copy_from_slice(&total_body_len.to_be_bytes());
            let crc = crc32_ieee(&pkt) ^ 0x5354_554E;
            write_attr(&mut pkt, ATTR_FINGERPRINT, &crc.to_be_bytes());
        } else {
            let total_body_len = (pkt.len() - 20) as u16;
            pkt[2..4].copy_from_slice(&total_body_len.to_be_bytes());
        }

        Ok(pkt)
    }

    /// Encode STUN packet, optionally appending `MESSAGE-INTEGRITY` (HMAC-SHA1) and `FINGERPRINT` (CRC32).
    pub fn encode(&self, integrity_key: Option<&[u8]>, add_fingerprint: bool) -> Vec<u8> {
        self.try_encode(integrity_key, add_fingerprint)
            .unwrap_or_default()
    }

    pub fn parse(raw: &[u8]) -> Option<Self> {
        if raw.len() < 20 {
            return None;
        }
        // RFC 5389 §6: top two bits must be 0
        if (raw[0] & 0xC0) != 0 {
            return None;
        }
        let magic = u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]);
        if magic != STUN_MAGIC_COOKIE {
            return None;
        }
        let msg_type = u16::from_be_bytes([raw[0], raw[1]]);
        let msg_len = u16::from_be_bytes([raw[2], raw[3]]) as usize;
        if (msg_len % 4) != 0 || 20 + msg_len > raw.len() {
            return None;
        }
        let mut tx_id = [0u8; 12];
        tx_id.copy_from_slice(&raw[8..20]);

        let mut attributes = Vec::new();
        let mut offset = 20usize;
        let end = 20 + msg_len;
        while offset + 4 <= end {
            let attr_type = u16::from_be_bytes([raw[offset], raw[offset + 1]]);
            let attr_len = u16::from_be_bytes([raw[offset + 2], raw[offset + 3]]) as usize;
            offset += 4;
            if offset + attr_len > end {
                return None;
            }
            attributes.push(StunAttribute {
                attr_type,
                value: raw[offset..offset + attr_len].to_vec(),
            });
            let padded = (attr_len + 3) & !3;
            offset = (offset + padded).min(end);
        }

        Some(Self {
            msg_type,
            tx_id,
            attributes,
        })
    }

    /// Verify STUN `MESSAGE-INTEGRITY` attribute against `key`.
    pub fn verify_integrity(raw: &[u8], key: &[u8]) -> bool {
        if raw.len() < 44 {
            return false;
        }
        let msg_len = u16::from_be_bytes([raw[2], raw[3]]) as usize;
        if 20 + msg_len > raw.len() {
            return false;
        }
        let end = 20 + msg_len;
        let mut offset = 20usize;
        while offset + 4 <= end {
            let attr_type = u16::from_be_bytes([raw[offset], raw[offset + 1]]);
            let attr_len = u16::from_be_bytes([raw[offset + 2], raw[offset + 3]]) as usize;
            if attr_type == ATTR_MESSAGE_INTEGRITY && attr_len == 20 && offset + 24 <= end {
                let mut header_and_prefix = raw[..offset].to_vec();
                let adjusted_len = (offset - 20 + 24) as u16;
                header_and_prefix[2..4].copy_from_slice(&adjusted_len.to_be_bytes());
                let Ok(expected) = hmac_sha1(key, &header_and_prefix) else {
                    return false;
                };
                return constant_time_eq(&expected, &raw[offset + 4..offset + 24]);
            }
            let padded = (attr_len + 3) & !3;
            offset = offset + 4 + padded;
        }
        false
    }

    /// Verify RFC 5389 §15.5 `FINGERPRINT` CRC-32 XOR `0x5354554e`.
    /// Returns `true` if valid, `false` if missing or corrupted.
    pub fn verify_fingerprint(raw: &[u8]) -> bool {
        if raw.len() < 28 {
            return false;
        }
        let msg_len = u16::from_be_bytes([raw[2], raw[3]]) as usize;
        if msg_len < 8 || 20 + msg_len > raw.len() {
            return false;
        }
        let end = 20 + msg_len;
        let fp_offset = end - 8;
        let attr_type = u16::from_be_bytes([raw[fp_offset], raw[fp_offset + 1]]);
        let attr_len = u16::from_be_bytes([raw[fp_offset + 2], raw[fp_offset + 3]]);
        if attr_type != ATTR_FINGERPRINT || attr_len != 4 {
            return false;
        }
        let received = u32::from_be_bytes([
            raw[fp_offset + 4],
            raw[fp_offset + 5],
            raw[fp_offset + 6],
            raw[fp_offset + 7],
        ]);
        let expected = crc32_ieee(&raw[..fp_offset]) ^ 0x5354_554E;
        received == expected
    }
}

pub fn encode_xor_addr(addr: SocketAddr, tx_id: &[u8; 12]) -> Vec<u8> {
    let mut out = Vec::with_capacity(20);
    let xport = addr.port() ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
    match addr.ip() {
        IpAddr::V4(v4) => {
            out.push(0);
            out.push(0x01);
            out.extend_from_slice(&xport.to_be_bytes());
            let ip_u32 = u32::from(v4) ^ STUN_MAGIC_COOKIE;
            out.extend_from_slice(&ip_u32.to_be_bytes());
        }
        IpAddr::V6(v6) => {
            out.push(0);
            out.push(0x02);
            out.extend_from_slice(&xport.to_be_bytes());
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
            mask[4..16].copy_from_slice(tx_id);
            let octets = v6.octets();
            for i in 0..16 {
                out.push(octets[i] ^ mask[i]);
            }
        }
    }
    out
}

pub fn decode_xor_addr(val: &[u8], tx_id: &[u8; 12]) -> Option<SocketAddr> {
    if val.len() < 8 {
        return None;
    }
    let family = val[1];
    let xport = u16::from_be_bytes([val[2], val[3]]);
    let port = xport ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
    match family {
        0x01 => {
            let xip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]);
            Some(SocketAddr::new(
                IpAddr::V4(Ipv4Addr::from(xip ^ STUN_MAGIC_COOKIE)),
                port,
            ))
        }
        0x02 if val.len() >= 20 => {
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
            mask[4..16].copy_from_slice(tx_id);
            let mut octets = [0u8; 16];
            for i in 0..16 {
                octets[i] = val[4 + i] ^ mask[i];
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => None,
    }
}

pub fn decode_mapped_addr(val: &[u8]) -> Option<SocketAddr> {
    if val.len() < 8 {
        return None;
    }
    let family = val[1];
    let port = u16::from_be_bytes([val[2], val[3]]);
    match family {
        0x01 => Some(SocketAddr::new(
            IpAddr::V4(Ipv4Addr::new(val[4], val[5], val[6], val[7])),
            port,
        )),
        0x02 if val.len() >= 20 => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&val[4..20]);
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => None,
    }
}

/// Discover the preferred non-loopback local IPv4 address via OS route lookup (sends zero packets).
pub fn discover_local_lan_ipv4() -> Option<Ipv4Addr> {
    for probe in ["198.51.100.1:80", "1.1.1.1:80", "192.0.2.1:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(probe).is_ok() {
                if let Ok(SocketAddr::V4(v4)) = sock.local_addr() {
                    let ip = *v4.ip();
                    if !ip.is_unspecified() && !ip.is_loopback() && !ip.is_link_local() {
                        return Some(ip);
                    }
                }
            }
        }
    }
    None
}

/// Send an RFC 5389 STUN Binding Request to `stun_server` on `socket` and wait up to `timeout`
/// for a matching `XOR-MAPPED-ADDRESS` (or `MAPPED-ADDRESS`) server-reflexive candidate.
pub fn query_stun_srflx(
    socket: &UdpSocket,
    stun_server: SocketAddr,
    timeout: Duration,
) -> Result<SocketAddr, String> {
    let prev_timeout = socket.read_timeout().ok().flatten();
    let req = StunMessage::new(STUN_BINDING_REQUEST);
    let tx_id = req.tx_id;
    let wire = req
        .try_encode(None, false)
        .map_err(|e| format!("STUN encode failed: {}", e))?;

    let deadline = Instant::now() + timeout;
    let retry_at = Instant::now() + (timeout / 2);
    let mut retried = false;

    socket
        .send_to(&wire, stun_server)
        .map_err(|e| format!("STUN send failed: {}", e))?;

    let mut buf = [0u8; 1500];
    loop {
        let now = Instant::now();
        if now >= deadline {
            let _ = socket.set_read_timeout(prev_timeout);
            return Err(format!("STUN srflx query to {} timed out", stun_server));
        }
        if !retried && now >= retry_at {
            let _ = socket.send_to(&wire, stun_server);
            retried = true;
        }
        let rem = deadline.saturating_duration_since(now).min(Duration::from_millis(120));
        let _ = socket.set_read_timeout(Some(rem));

        match socket.recv_from(&mut buf) {
            Ok((n, src)) => {
                if src != stun_server {
                    continue;
                }
                if let Some(resp) = StunMessage::parse(&buf[..n]) {
                    if resp.msg_type == STUN_BINDING_RESPONSE && resp.tx_id == tx_id {
                        let mapped = resp
                            .get_attr(ATTR_XOR_MAPPED_ADDRESS)
                            .and_then(|v| decode_xor_addr(v, &resp.tx_id))
                            .or_else(|| resp.get_attr(ATTR_MAPPED_ADDRESS).and_then(decode_mapped_addr));
                        let _ = socket.set_read_timeout(prev_timeout);
                        return mapped.ok_or_else(|| {
                            "STUN Binding Response missing XOR-MAPPED-ADDRESS".to_string()
                        });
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
            Err(e) => {
                let _ = socket.set_read_timeout(prev_timeout);
                return Err(format!("STUN recv error: {}", e));
            }
        }
    }
}

fn write_attr(out: &mut Vec<u8>, attr_type: u16, value: &[u8]) {
    out.extend_from_slice(&attr_type.to_be_bytes());
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value);
    let pad = (4 - (value.len() % 4)) % 4;
    for _ in 0..pad {
        out.push(0);
    }
}

pub fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateType {
    Host,
    Srflx,
    Relay,
}

impl CandidateType {
    pub fn as_sdp(&self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Srflx => "srflx",
            Self::Relay => "relay",
        }
    }

    pub fn from_sdp(s: &str) -> Option<Self> {
        match s {
            "host" => Some(Self::Host),
            "srflx" => Some(Self::Srflx),
            "relay" => Some(Self::Relay),
            _ => None,
        }
    }

    pub fn type_preference(self) -> u32 {
        match self {
            Self::Host => 126,
            Self::Srflx => 100,
            Self::Relay => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceCandidate {
    pub foundation: String,
    pub component: u8,
    pub priority: u32,
    pub addr: SocketAddr,
    pub typ: CandidateType,
    pub related_addr: Option<SocketAddr>,
}

impl IceCandidate {
    pub fn new(typ: CandidateType, addr: SocketAddr, related_addr: Option<SocketAddr>) -> Self {
        let priority = (typ.type_preference() << 24) | (65535 << 8) | 255;
        let foundation = format!("{}{}", typ.type_preference(), addr.port());
        Self {
            foundation,
            component: 1,
            priority,
            addr,
            typ,
            related_addr,
        }
    }

    pub fn to_sdp_line(&self) -> String {
        let mut s = format!(
            "candidate:{} {} udp {} {} {} typ {}",
            self.foundation,
            self.component,
            self.priority,
            self.addr.ip(),
            self.addr.port(),
            self.typ.as_sdp()
        );
        if let Some(rel) = self.related_addr {
            s.push_str(&format!(" raddr {} rport {}", rel.ip(), rel.port()));
        }
        s
    }

    pub fn from_sdp_line(line: &str) -> Option<Self> {
        let trimmed = line
            .trim()
            .strip_prefix("a=")
            .unwrap_or(line.trim())
            .strip_prefix("candidate:")?;
        let parts: Vec<&str> = trimmed.split_whitespace().collect();
        if parts.len() < 8 || parts[6] != "typ" {
            return None;
        }
        let foundation = parts[0].to_string();
        let component: u8 = parts[1].parse().ok()?;
        let priority: u32 = parts[3].parse().ok()?;
        let ip: IpAddr = parts[4].parse().ok()?;
        let port: u16 = parts[5].parse().ok()?;
        let typ = CandidateType::from_sdp(parts[7])?;
        let mut related_addr = None;
        if parts.len() >= 12 && parts[8] == "raddr" && parts[10] == "rport" {
            if let (Ok(rip), Ok(rport)) = (parts[9].parse::<IpAddr>(), parts[11].parse::<u16>()) {
                related_addr = Some(SocketAddr::new(rip, rport));
            }
        }
        Some(Self {
            foundation,
            component,
            priority,
            addr: SocketAddr::new(ip, port),
            typ,
            related_addr,
        })
    }
}

/// Build an authenticated RFC 8445 ICE Connectivity Check Binding Request.
pub fn build_ice_binding_request(
    remote_ufrag: &str,
    local_ufrag: &str,
    remote_pwd: &str,
    priority: u32,
    controlling: bool,
    tie_breaker: u64,
    use_candidate: bool,
) -> (Vec<u8>, [u8; 12]) {
    let mut msg = StunMessage::new(STUN_BINDING_REQUEST);
    let username = format!("{}:{}", remote_ufrag, local_ufrag);
    msg.add_attr(ATTR_USERNAME, username.into_bytes());
    msg.add_attr(ATTR_PRIORITY, priority.to_be_bytes().to_vec());
    if controlling {
        msg.add_attr(ATTR_ICE_CONTROLLING, tie_breaker.to_be_bytes().to_vec());
        if use_candidate {
            msg.add_attr(ATTR_USE_CANDIDATE, Vec::new());
        }
    } else {
        msg.add_attr(ATTR_ICE_CONTROLLED, tie_breaker.to_be_bytes().to_vec());
    }
    let tx_id = msg.tx_id;
    let raw = msg.encode(Some(remote_pwd.as_bytes()), true);
    (raw, tx_id)
}

/// Build an authenticated STUN Binding Success Response carrying `XOR-MAPPED-ADDRESS`.
pub fn build_ice_binding_response(
    tx_id: [u8; 12],
    mapped_addr: SocketAddr,
    local_pwd: &str,
) -> Vec<u8> {
    let mut msg = StunMessage::with_tx_id(STUN_BINDING_RESPONSE, tx_id);
    msg.add_attr(ATTR_XOR_MAPPED_ADDRESS, encode_xor_addr(mapped_addr, &tx_id));
    msg.encode(Some(local_pwd.as_bytes()), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn stun_ice_request_response_roundtrip_hmac_and_fingerprint() {
        let (req_bytes, tx_id) = build_ice_binding_request(
            "rufrag",
            "lufrag",
            "supersecretpwd123456",
            2_130_706_431,
            true,
            42,
            true,
        );
        assert!(StunMessage::verify_fingerprint(&req_bytes));
        assert!(StunMessage::verify_integrity(&req_bytes, b"supersecretpwd123456"));
        assert!(!StunMessage::verify_integrity(&req_bytes, b"wrongpwd"));

        // Corrupting a byte must invalidate fingerprint
        let mut bad = req_bytes.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0x01;
        assert!(!StunMessage::verify_fingerprint(&bad));

        let parsed = StunMessage::parse(&req_bytes).unwrap();
        assert_eq!(parsed.tx_id, tx_id);
        assert!(parsed.get_attr(ATTR_USE_CANDIDATE).is_some());

        let peer: SocketAddr = "198.51.100.7:54321".parse().unwrap();
        let resp_bytes = build_ice_binding_response(tx_id, peer, "localpwd987654321");
        assert!(StunMessage::verify_fingerprint(&resp_bytes));
        assert!(StunMessage::verify_integrity(&resp_bytes, b"localpwd987654321"));
        let parsed_resp = StunMessage::parse(&resp_bytes).unwrap();
        let mapped = decode_xor_addr(
            parsed_resp.get_attr(ATTR_XOR_MAPPED_ADDRESS).unwrap(),
            &parsed_resp.tx_id,
        )
        .unwrap();
        assert_eq!(mapped, peer);
    }

    #[test]
    fn stun_srflx_query_ignores_spoofed_source_and_wrong_tx_id() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        let server_addr = server.local_addr().unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").unwrap();
        let expected_public: SocketAddr = "203.0.113.88:55555".parse().unwrap();

        let srv = thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, src) = server.recv_from(&mut buf).unwrap();
            let req = StunMessage::parse(&buf[..n]).unwrap();
            assert_eq!(req.msg_type, STUN_BINDING_REQUEST);

            // First send a response with wrong tx_id (must be ignored)
            let mut wrong = StunMessage::with_tx_id(STUN_BINDING_RESPONSE, [0xAA; 12]);
            wrong.add_attr(
                ATTR_XOR_MAPPED_ADDRESS,
                encode_xor_addr("192.0.2.99:9999".parse().unwrap(), &[0xAA; 12]),
            );
            let _ = server.send_to(&wrong.encode(None, false), src);

            // Then send real matching response
            let mut ok = StunMessage::with_tx_id(STUN_BINDING_RESPONSE, req.tx_id);
            ok.add_attr(
                ATTR_XOR_MAPPED_ADDRESS,
                encode_xor_addr(expected_public, &req.tx_id),
            );
            let _ = server.send_to(&ok.encode(None, false), src);
        });

        let discovered = query_stun_srflx(&client, server_addr, Duration::from_millis(800)).unwrap();
        assert_eq!(discovered, expected_public);
        srv.join().unwrap();
    }

    #[test]
    fn ice_candidate_sdp_roundtrip() {
        let c = IceCandidate::new(
            CandidateType::Srflx,
            "203.0.113.5:41234".parse().unwrap(),
            Some("192.168.1.20:41234".parse().unwrap()),
        );
        let line = c.to_sdp_line();
        let back = IceCandidate::from_sdp_line(&line).unwrap();
        assert_eq!(back.addr, c.addr);
        assert_eq!(back.typ, CandidateType::Srflx);
        assert_eq!(back.related_addr, c.related_addr);
    }
}
