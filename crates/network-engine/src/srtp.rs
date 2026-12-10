// SPDX-License-Identifier: GPL-3.0-or-later
//! RFC 3711 SRTP / SRTCP (`AES_CM_128_HMAC_SHA1_80`) encryption, authentication,
//! key derivation function (KDF), rollover counter (ROC), and 64-packet replay protection.

use crate::crypto::{aes_128_ctr, constant_time_eq, hmac_sha1, CryptoError};

const SRTP_AUTH_TAG_LEN: usize = 10; // HMAC-SHA1-80
const SRTCP_INDEX_LEN: usize = 4;

const LABEL_SRTP_ENC: u8 = 0x00;
const LABEL_SRTP_AUTH: u8 = 0x01;
const LABEL_SRTP_SALT: u8 = 0x02;
const LABEL_SRTCP_ENC: u8 = 0x03;
const LABEL_SRTCP_AUTH: u8 = 0x04;
const LABEL_SRTCP_SALT: u8 = 0x05;

/// Derive session key material using RFC 3711 §4.3.1 AES-128-CM PRF.
fn kdf_derive(master_key: &[u8; 16], master_salt: &[u8; 14], label: u8, out_len: usize) -> Result<Vec<u8>, CryptoError> {
    let mut x = [0u8; 16];
    x[..14].copy_from_slice(master_salt);
    x[7] ^= label;
    let zeros = vec![0u8; out_len];
    aes_128_ctr(master_key, &x, &zeros)
}

#[derive(Clone)]
struct SessionKeys {
    enc_key: [u8; 16],
    salt: [u8; 14],
    auth_key: [u8; 20],
}

impl SessionKeys {
    fn derive(master_key: &[u8; 16], master_salt: &[u8; 14], is_rtcp: bool) -> Result<Self, CryptoError> {
        let (l_enc, l_auth, l_salt) = if is_rtcp {
            (LABEL_SRTCP_ENC, LABEL_SRTCP_AUTH, LABEL_SRTCP_SALT)
        } else {
            (LABEL_SRTP_ENC, LABEL_SRTP_AUTH, LABEL_SRTP_SALT)
        };
        let enc = kdf_derive(master_key, master_salt, l_enc, 16)?;
        let salt = kdf_derive(master_key, master_salt, l_salt, 14)?;
        let auth = kdf_derive(master_key, master_salt, l_auth, 20)?;
        let mut enc_key = [0u8; 16];
        let mut salt_arr = [0u8; 14];
        let mut auth_key = [0u8; 20];
        enc_key.copy_from_slice(&enc);
        salt_arr.copy_from_slice(&salt);
        auth_key.copy_from_slice(&auth);
        Ok(Self {
            enc_key,
            salt: salt_arr,
            auth_key,
        })
    }

    fn build_iv(&self, ssrc: u32, index: u64) -> [u8; 16] {
        // RFC 3711 §4.1.1: IV = (k_s * 2^16) XOR (SSRC * 2^64) XOR (i * 2^16)
        let mut iv = [0u8; 16];
        iv[..14].copy_from_slice(&self.salt);
        let ssrc_b = ssrc.to_be_bytes();
        for i in 0..4 {
            iv[4 + i] ^= ssrc_b[i];
        }
        let idx_b = index.to_be_bytes(); // 8 bytes; low 6 bytes go into iv[8..14]
        for i in 0..6 {
            iv[8 + i] ^= idx_b[2 + i];
        }
        iv
    }
}

/// RFC 3711 SRTP/SRTCP directional context with 64-packet sliding replay window.
pub struct SrtpContext {
    rtp_keys: SessionKeys,
    rtcp_keys: SessionKeys,
    roc: u32,
    s_l: u16,
    initialized: bool,
    replay_mask: u64,
    srtcp_tx_index: u32,
    srtcp_rx_max: u32,
    srtcp_replay_mask: u64,
    srtcp_rx_init: bool,
}

impl SrtpContext {
    pub fn new(master_key: &[u8; 16], master_salt: &[u8; 14]) -> Result<Self, CryptoError> {
        Ok(Self {
            rtp_keys: SessionKeys::derive(master_key, master_salt, false)?,
            rtcp_keys: SessionKeys::derive(master_key, master_salt, true)?,
            roc: 0,
            s_l: 0,
            initialized: false,
            replay_mask: 0,
            srtcp_tx_index: 0,
            srtcp_rx_max: 0,
            srtcp_replay_mask: 0,
            srtcp_rx_init: false,
        })
    }

    fn rtp_header_len(pkt: &[u8]) -> Result<usize, CryptoError> {
        if pkt.len() < 12 {
            return Err(CryptoError("RTP packet shorter than 12 bytes".into()));
        }
        let csrc_count = (pkt[0] & 0x0F) as usize;
        let has_ext = (pkt[0] & 0x10) != 0;
        let mut offset = 12 + csrc_count * 4;
        if offset > pkt.len() {
            return Err(CryptoError("RTP CSRC list truncated".into()));
        }
        if has_ext {
            if offset + 4 > pkt.len() {
                return Err(CryptoError("RTP header extension truncated".into()));
            }
            let ext_words = u16::from_be_bytes([pkt[offset + 2], pkt[offset + 3]]) as usize;
            offset += 4 + ext_words * 4;
            if offset > pkt.len() {
                return Err(CryptoError("RTP extension payload truncated".into()));
            }
        }
        Ok(offset)
    }

    /// Estimate RFC 3711 §3.3.1 packet index and ROC for `seq`.
    fn estimate_index(&self, seq: u16) -> (u32, u64) {
        if !self.initialized {
            return (0, seq as u64);
        }
        let v = if self.s_l < 32_768 {
            if seq as i32 - self.s_l as i32 > 32_768 {
                self.roc.wrapping_sub(1)
            } else {
                self.roc
            }
        } else if (self.s_l as i32) - 32_768 > seq as i32 {
            self.roc.wrapping_add(1)
        } else {
            self.roc
        };
        (v, ((v as u64) << 16) | (seq as u64))
    }

    /// Encrypt and authenticate an outgoing RTP packet -> SRTP packet.
    pub fn protect_rtp(&mut self, rtp_packet: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let hdr_len = Self::rtp_header_len(rtp_packet)?;
        let seq = u16::from_be_bytes([rtp_packet[2], rtp_packet[3]]);
        let ssrc = u32::from_be_bytes([rtp_packet[8], rtp_packet[9], rtp_packet[10], rtp_packet[11]]);

        let (roc, index) = self.estimate_index(seq);
        if !self.initialized {
            self.initialized = true;
            self.s_l = seq;
            self.roc = 0;
        } else if (roc > self.roc) || (roc == self.roc && seq > self.s_l) {
            self.roc = roc;
            self.s_l = seq;
        }

        let iv = self.rtp_keys.build_iv(ssrc, index);
        let enc_payload = aes_128_ctr(&self.rtp_keys.enc_key, &iv, &rtp_packet[hdr_len..])?;

        let mut out = Vec::with_capacity(rtp_packet.len() + SRTP_AUTH_TAG_LEN);
        out.extend_from_slice(&rtp_packet[..hdr_len]);
        out.extend_from_slice(&enc_payload);

        // HMAC-SHA1 over (SRTP_packet || ROC)
        let mut auth_buf = Vec::with_capacity(out.len() + 4);
        auth_buf.extend_from_slice(&out);
        auth_buf.extend_from_slice(&roc.to_be_bytes());
        let tag = hmac_sha1(&self.rtp_keys.auth_key, &auth_buf);
        out.extend_from_slice(&tag[..SRTP_AUTH_TAG_LEN]);
        Ok(out)
    }

    /// Authenticate, check 64-packet replay window, and decrypt an incoming SRTP packet -> RTP packet.
    pub fn unprotect_rtp(&mut self, srtp_packet: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if srtp_packet.len() < 12 + SRTP_AUTH_TAG_LEN {
            return Err(CryptoError("SRTP packet too short".into()));
        }
        let body_len = srtp_packet.len() - SRTP_AUTH_TAG_LEN;
        let body = &srtp_packet[..body_len];
        let recv_tag = &srtp_packet[body_len..];
        let hdr_len = Self::rtp_header_len(body)?;

        let seq = u16::from_be_bytes([body[2], body[3]]);
        let ssrc = u32::from_be_bytes([body[8], body[9], body[10], body[11]]);
        let (est_roc, index) = self.estimate_index(seq);

        // Replay check BEFORE decrypting (and verified after HMAC)
        if self.initialized {
            let max_idx = ((self.roc as u64) << 16) | (self.s_l as u64);
            if index <= max_idx {
                let delta = max_idx - index;
                if delta >= 64 || ((self.replay_mask >> delta) & 1) != 0 {
                    return Err(CryptoError("SRTP replay or overly old packet rejected".into()));
                }
            }
        }

        // Verify HMAC-SHA1-80
        let mut auth_buf = Vec::with_capacity(body.len() + 4);
        auth_buf.extend_from_slice(body);
        auth_buf.extend_from_slice(&est_roc.to_be_bytes());
        let expected_tag = hmac_sha1(&self.rtp_keys.auth_key, &auth_buf);
        if !constant_time_eq(recv_tag, &expected_tag[..SRTP_AUTH_TAG_LEN]) {
            return Err(CryptoError("SRTP authentication tag verification failed".into()));
        }

        // Update replay window & ROC after authentication succeeds
        if !self.initialized {
            self.initialized = true;
            self.roc = est_roc;
            self.s_l = seq;
            self.replay_mask = 1;
        } else {
            let max_idx = ((self.roc as u64) << 16) | (self.s_l as u64);
            if index > max_idx {
                let shift = index - max_idx;
                self.replay_mask = if shift >= 64 {
                    1
                } else {
                    (self.replay_mask << shift) | 1
                };
                self.roc = est_roc;
                self.s_l = seq;
            } else {
                let delta = max_idx - index;
                self.replay_mask |= 1u64 << delta;
            }
        }

        let iv = self.rtp_keys.build_iv(ssrc, index);
        let plain_payload = aes_128_ctr(&self.rtp_keys.enc_key, &iv, &body[hdr_len..])?;

        let mut out = Vec::with_capacity(body.len());
        out.extend_from_slice(&body[..hdr_len]);
        out.extend_from_slice(&plain_payload);
        Ok(out)
    }

    /// Encrypt and authenticate an outgoing RTCP packet -> SRTCP (RFC 3711 §3.4).
    pub fn protect_rtcp(&mut self, rtcp_packet: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if rtcp_packet.len() < 8 {
            return Err(CryptoError("RTCP packet shorter than 8 bytes".into()));
        }
        let ssrc = u32::from_be_bytes([rtcp_packet[4], rtcp_packet[5], rtcp_packet[6], rtcp_packet[7]]);
        let idx = self.srtcp_tx_index & 0x7FFF_FFFF;
        self.srtcp_tx_index = self.srtcp_tx_index.wrapping_add(1) & 0x7FFF_FFFF;

        let iv = self.rtcp_keys.build_iv(ssrc, idx as u64);
        let enc_body = aes_128_ctr(&self.rtcp_keys.enc_key, &iv, &rtcp_packet[8..])?;

        let mut out = Vec::with_capacity(rtcp_packet.len() + SRTCP_INDEX_LEN + SRTP_AUTH_TAG_LEN);
        out.extend_from_slice(&rtcp_packet[..8]);
        out.extend_from_slice(&enc_body);
        let e_and_idx = 0x8000_0000u32 | idx;
        out.extend_from_slice(&e_and_idx.to_be_bytes());
        let tag = hmac_sha1(&self.rtcp_keys.auth_key, &out);
        out.extend_from_slice(&tag[..SRTP_AUTH_TAG_LEN]);
        Ok(out)
    }

    /// Authenticate and decrypt an incoming SRTCP packet -> RTCP.
    pub fn unprotect_rtcp(&mut self, srtcp_packet: &[u8]) -> Result<Vec<u8>, CryptoError> {
        if srtcp_packet.len() < 8 + SRTCP_INDEX_LEN + SRTP_AUTH_TAG_LEN {
            return Err(CryptoError("SRTCP packet too short".into()));
        }
        let auth_portion_len = srtcp_packet.len() - SRTP_AUTH_TAG_LEN;
        let auth_portion = &srtcp_packet[..auth_portion_len];
        let recv_tag = &srtcp_packet[auth_portion_len..];

        let expected_tag = hmac_sha1(&self.rtcp_keys.auth_key, auth_portion);
        if !constant_time_eq(recv_tag, &expected_tag[..SRTP_AUTH_TAG_LEN]) {
            return Err(CryptoError("SRTCP authentication tag mismatch".into()));
        }

        let idx_offset = auth_portion_len - SRTCP_INDEX_LEN;
        let e_and_idx = u32::from_be_bytes([
            auth_portion[idx_offset],
            auth_portion[idx_offset + 1],
            auth_portion[idx_offset + 2],
            auth_portion[idx_offset + 3],
        ]);
        let encrypted = (e_and_idx & 0x8000_0000) != 0;
        let idx = e_and_idx & 0x7FFF_FFFF;

        if self.srtcp_rx_init {
            if idx <= self.srtcp_rx_max {
                let delta = self.srtcp_rx_max - idx;
                if delta >= 64 || ((self.srtcp_replay_mask >> delta) & 1) != 0 {
                    return Err(CryptoError("SRTCP replay rejected".into()));
                }
                self.srtcp_replay_mask |= 1u64 << delta;
            } else {
                let shift = idx - self.srtcp_rx_max;
                self.srtcp_replay_mask = if shift >= 64 {
                    1
                } else {
                    (self.srtcp_replay_mask << shift) | 1
                };
                self.srtcp_rx_max = idx;
            }
        } else {
            self.srtcp_rx_init = true;
            self.srtcp_rx_max = idx;
            self.srtcp_replay_mask = 1;
        }

        let mut out = Vec::with_capacity(idx_offset);
        out.extend_from_slice(&auth_portion[..8]);
        if encrypted {
            let ssrc = u32::from_be_bytes([auth_portion[4], auth_portion[5], auth_portion[6], auth_portion[7]]);
            let iv = self.rtcp_keys.build_iv(ssrc, idx as u64);
            let plain = aes_128_ctr(&self.rtcp_keys.enc_key, &iv, &auth_portion[8..idx_offset])?;
            out.extend_from_slice(&plain);
        } else {
            out.extend_from_slice(&auth_portion[8..idx_offset]);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn srtp_protects_detects_tampering_and_blocks_replays() {
        let key = [0x11u8; 16];
        let salt = [0x22u8; 14];
        let mut tx = SrtpContext::new(&key, &salt).unwrap();
        let mut rx = SrtpContext::new(&key, &salt).unwrap();

        let mut rtp = vec![0x80, 111, 0x00, 0x01, 0, 0, 0x03, 0xC0, 0xDE, 0xAD, 0xBE, 0xEF];
        rtp.extend_from_slice(b"opus-frame-bytes-1234567890");

        let protected = tx.protect_rtp(&rtp).unwrap();
        assert_ne!(&protected[12..rtp.len()], &rtp[12..]); // payload is encrypted

        let decrypted = rx.unprotect_rtp(&protected).unwrap();
        assert_eq!(decrypted, rtp);

        // Replay must be rejected
        assert!(rx.unprotect_rtp(&protected).is_err());

        // Tampered ciphertext must fail authentication
        let mut tampered = protected.clone();
        tampered[14] ^= 0xFF;
        assert!(rx.unprotect_rtp(&tampered).is_err());
    }

    #[test]
    fn srtcp_roundtrip_and_replay_protection() {
        let key = [0x33u8; 16];
        let salt = [0x44u8; 14];
        let mut tx = SrtpContext::new(&key, &salt).unwrap();
        let mut rx = SrtpContext::new(&key, &salt).unwrap();

        let rtcp = vec![0x80, 200, 0x00, 0x06, 0x12, 0x34, 0x56, 0x78, 1, 2, 3, 4, 5, 6, 7, 8];
        let enc = tx.protect_rtcp(&rtcp).unwrap();
        let dec = rx.unprotect_rtcp(&enc).unwrap();
        assert_eq!(dec, rtcp);
        assert!(rx.unprotect_rtcp(&enc).is_err());
    }
}
