// SPDX-License-Identifier: GPL-3.0-or-later
//! Safe Rust bindings to OpenSSL 3 crypto primitives and DTLS 1.2 + `use_srtp` handshakes.

use std::ffi::{c_char, c_int, CStr};
use std::fmt;
use std::ptr;

#[repr(C)]
struct B2BDtlsRaw {
    _private: [u8; 0],
}

extern "C" {
    fn b2b_rand_bytes(buf: *mut u8, len: usize) -> c_int;
    fn b2b_sha1(data: *const u8, len: usize, out: *mut u8) -> c_int;
    fn b2b_sha256(data: *const u8, len: usize, out: *mut u8) -> c_int;
    fn b2b_md5(data: *const u8, len: usize, out: *mut u8) -> c_int;
    fn b2b_hmac_sha1(
        key: *const u8,
        key_len: usize,
        data: *const u8,
        data_len: usize,
        out: *mut u8,
    ) -> c_int;
    fn b2b_aes_128_ctr(
        key: *const u8,
        iv: *const u8,
        input: *const u8,
        len: usize,
        output: *mut u8,
    ) -> c_int;
    fn b2b_dtls_new(is_server: c_int, fingerprint_out: *mut c_char, fp_cap: usize) -> *mut B2BDtlsRaw;
    fn b2b_dtls_step(
        d: *mut B2BDtlsRaw,
        in_pkt: *const u8,
        in_len: usize,
        out_pkt: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
    fn b2b_dtls_peer_fingerprint(d: *mut B2BDtlsRaw, fp_out: *mut c_char, fp_cap: usize) -> c_int;
    fn b2b_dtls_export_srtp_keys(d: *mut B2BDtlsRaw, out: *mut u8) -> c_int;
    fn b2b_dtls_send_app(
        d: *mut B2BDtlsRaw,
        plain: *const u8,
        plain_len: usize,
        out_dgram: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
    fn b2b_dtls_recv_app(
        d: *mut B2BDtlsRaw,
        in_dgram: *const u8,
        in_len: usize,
        plain_out: *mut u8,
        plain_cap: usize,
        plain_len: *mut usize,
        reply_out: *mut u8,
        reply_cap: usize,
        reply_len: *mut usize,
    ) -> c_int;
    fn b2b_dtls_free(d: *mut B2BDtlsRaw);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CryptoError(pub String);

impl fmt::Display for CryptoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "crypto error: {}", self.0)
    }
}

impl std::error::Error for CryptoError {}

pub fn random_bytes(buf: &mut [u8]) -> Result<(), CryptoError> {
    let rc = unsafe { b2b_rand_bytes(buf.as_mut_ptr(), buf.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(CryptoError("OpenSSL RAND_bytes failed".into()))
    }
}

pub fn random_hex(num_bytes: usize) -> Result<String, CryptoError> {
    let mut raw = vec![0u8; num_bytes];
    random_bytes(&mut raw)?;
    Ok(hex_encode(&raw))
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut out = [0u8; 20];
    let rc = unsafe { b2b_sha1(data.as_ptr(), data.len(), out.as_mut_ptr()) };
    assert_eq!(rc, 0, "OpenSSL SHA1 failed");
    out
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let rc = unsafe { b2b_sha256(data.as_ptr(), data.len(), out.as_mut_ptr()) };
    assert_eq!(rc, 0, "OpenSSL SHA256 failed");
    out
}

pub fn md5(data: &[u8]) -> [u8; 16] {
    let mut out = [0u8; 16];
    let rc = unsafe { b2b_md5(data.as_ptr(), data.len(), out.as_mut_ptr()) };
    assert_eq!(rc, 0, "OpenSSL MD5 failed");
    out
}

pub fn hmac_sha1(key: &[u8], data: &[u8]) -> [u8; 20] {
    let mut out = [0u8; 20];
    let rc = unsafe {
        b2b_hmac_sha1(
            key.as_ptr(),
            key.len(),
            data.as_ptr(),
            data.len(),
            out.as_mut_ptr(),
        )
    };
    assert_eq!(rc, 0, "OpenSSL HMAC-SHA1 failed");
    out
}

pub fn aes_128_ctr(key: &[u8; 16], iv: &[u8; 16], input: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let mut out = vec![0u8; input.len()];
    let rc = unsafe {
        b2b_aes_128_ctr(
            key.as_ptr(),
            iv.as_ptr(),
            input.as_ptr(),
            input.len(),
            out.as_mut_ptr(),
        )
    };
    if rc == 0 {
        Ok(out)
    } else {
        Err(CryptoError("OpenSSL AES-128-CTR failed".into()))
    }
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DtlsRole {
    Client,
    Server,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrtpMasterKeys {
    pub local_master_key: [u8; 16],
    pub local_master_salt: [u8; 14],
    pub remote_master_key: [u8; 16],
    pub remote_master_salt: [u8; 14],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DtlsStepStatus {
    InProgress(Vec<u8>),
    Complete(Vec<u8>),
}

/// Non-blocking DTLS 1.2 + `use_srtp` peer session over memory BIOs.
pub struct DtlsSession {
    raw: *mut B2BDtlsRaw,
    role: DtlsRole,
    local_fingerprint: String,
    handshake_complete: bool,
}

unsafe impl Send for DtlsSession {}

impl DtlsSession {
    pub fn new(role: DtlsRole) -> Result<Self, CryptoError> {
        let mut fp_buf = [0i8; 128];
        let is_server = match role {
            DtlsRole::Server => 1,
            DtlsRole::Client => 0,
        };
        let raw = unsafe { b2b_dtls_new(is_server, fp_buf.as_mut_ptr(), fp_buf.len()) };
        if raw.is_null() {
            return Err(CryptoError("failed to initialize OpenSSL DTLS 1.2 context".into()));
        }
        let local_fingerprint = unsafe {
            CStr::from_ptr(fp_buf.as_ptr())
                .to_string_lossy()
                .into_owned()
        };
        Ok(Self {
            raw,
            role,
            local_fingerprint,
            handshake_complete: false,
        })
    }

    pub fn role(&self) -> DtlsRole {
        self.role
    }

    pub fn local_fingerprint(&self) -> &str {
        &self.local_fingerprint
    }

    pub fn is_complete(&self) -> bool {
        self.handshake_complete
    }

    pub fn step(&mut self, incoming: Option<&[u8]>) -> Result<DtlsStepStatus, CryptoError> {
        let mut out_buf = vec![0u8; 4096];
        let mut out_len = 0usize;
        let (in_ptr, in_len) = match incoming {
            Some(b) if !b.is_empty() => (b.as_ptr(), b.len()),
            _ => (ptr::null(), 0),
        };
        let rc = unsafe {
            b2b_dtls_step(
                self.raw,
                in_ptr,
                in_len,
                out_buf.as_mut_ptr(),
                out_buf.len(),
                &mut out_len,
            )
        };
        out_buf.truncate(out_len);
        match rc {
            1 => {
                self.handshake_complete = true;
                Ok(DtlsStepStatus::Complete(out_buf))
            }
            0 => Ok(DtlsStepStatus::InProgress(out_buf)),
            _ => Err(CryptoError("DTLS 1.2 handshake failed".into())),
        }
    }

    pub fn peer_fingerprint(&self) -> Result<String, CryptoError> {
        let mut fp_buf = [0i8; 128];
        let rc = unsafe { b2b_dtls_peer_fingerprint(self.raw, fp_buf.as_mut_ptr(), fp_buf.len()) };
        if rc != 0 {
            return Err(CryptoError("unable to read remote DTLS peer certificate".into()));
        }
        Ok(unsafe {
            CStr::from_ptr(fp_buf.as_ptr())
                .to_string_lossy()
                .into_owned()
        })
    }

    /// Strict RFC 5764 / WebRTC SDP fingerprint verification (prevents MITM).
    pub fn verify_peer_fingerprint(&self, expected_sdp_fingerprint: &str) -> Result<(), CryptoError> {
        let actual = self.peer_fingerprint()?;
        let norm_actual = actual.trim().to_ascii_uppercase();
        let norm_expected = expected_sdp_fingerprint
            .trim()
            .strip_prefix("sha-256 ")
            .unwrap_or(expected_sdp_fingerprint.trim())
            .to_ascii_uppercase();
        if constant_time_eq(norm_actual.as_bytes(), norm_expected.as_bytes()) {
            Ok(())
        } else {
            Err(CryptoError(format!(
                "DTLS peer certificate fingerprint mismatch! expected={} actual={}",
                norm_expected, norm_actual
            )))
        }
    }

    /// Export RFC 5764 SRTP master keys & salts ordered by local/remote role.
    pub fn export_srtp_keys(&self) -> Result<SrtpMasterKeys, CryptoError> {
        let mut mat = [0u8; 60];
        let rc = unsafe { b2b_dtls_export_srtp_keys(self.raw, mat.as_mut_ptr()) };
        if rc != 0 {
            return Err(CryptoError("SSL_export_keying_material for DTLS-SRTP failed".into()));
        }
        let mut client_key = [0u8; 16];
        let mut server_key = [0u8; 16];
        let mut client_salt = [0u8; 14];
        let mut server_salt = [0u8; 14];
        client_key.copy_from_slice(&mat[0..16]);
        server_key.copy_from_slice(&mat[16..32]);
        client_salt.copy_from_slice(&mat[32..46]);
        server_salt.copy_from_slice(&mat[46..60]);

        match self.role {
            DtlsRole::Client => Ok(SrtpMasterKeys {
                local_master_key: client_key,
                local_master_salt: client_salt,
                remote_master_key: server_key,
                remote_master_salt: server_salt,
            }),
            DtlsRole::Server => Ok(SrtpMasterKeys {
                local_master_key: server_key,
                local_master_salt: server_salt,
                remote_master_key: client_key,
                remote_master_salt: client_salt,
            }),
        }
    }

    pub fn encrypt_control_datagram(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let mut out = vec![0u8; plaintext.len() + 256];
        let mut out_len = 0usize;
        let rc = unsafe {
            b2b_dtls_send_app(
                self.raw,
                plaintext.as_ptr(),
                plaintext.len(),
                out.as_mut_ptr(),
                out.len(),
                &mut out_len,
            )
        };
        if rc != 0 {
            return Err(CryptoError("DTLS control encrypt failed".into()));
        }
        out.truncate(out_len);
        Ok(out)
    }

    pub fn decrypt_control_datagram(
        &mut self,
        datagram: &[u8],
    ) -> Result<(Option<Vec<u8>>, Vec<u8>), CryptoError> {
        let mut plain = vec![0u8; 4096];
        let mut plain_len = 0usize;
        let mut reply = vec![0u8; 4096];
        let mut reply_len = 0usize;
        let rc = unsafe {
            b2b_dtls_recv_app(
                self.raw,
                datagram.as_ptr(),
                datagram.len(),
                plain.as_mut_ptr(),
                plain.len(),
                &mut plain_len,
                reply.as_mut_ptr(),
                reply.len(),
                &mut reply_len,
            )
        };
        reply.truncate(reply_len);
        match rc {
            1 => {
                plain.truncate(plain_len);
                Ok((Some(plain), reply))
            }
            0 => Ok((None, reply)),
            _ => Err(CryptoError("DTLS control decrypt failed".into())),
        }
    }
}

impl Drop for DtlsSession {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { b2b_dtls_free(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dtls_1_2_use_srtp_handshake_pinning_and_key_export() {
        let mut client = DtlsSession::new(DtlsRole::Client).unwrap();
        let mut server = DtlsSession::new(DtlsRole::Server).unwrap();
        let client_fp = client.local_fingerprint().to_string();
        let server_fp = server.local_fingerprint().to_string();
        assert_eq!(client_fp.len(), 95); // 32 bytes * 2 hex + 31 colons

        let mut c2s: Option<Vec<u8>> = None;
        let mut s2c: Option<Vec<u8>> = None;

        for _ in 0..20 {
            if !client.is_complete() || s2c.is_some() {
                match client.step(s2c.as_deref()).unwrap() {
                    DtlsStepStatus::InProgress(d) | DtlsStepStatus::Complete(d) => {
                        if !d.is_empty() {
                            c2s = Some(d);
                        }
                    }
                }
                s2c = None;
            }
            if !server.is_complete() || c2s.is_some() {
                match server.step(c2s.as_deref()).unwrap() {
                    DtlsStepStatus::InProgress(d) | DtlsStepStatus::Complete(d) => {
                        if !d.is_empty() {
                            s2c = Some(d);
                        }
                    }
                }
                c2s = None;
            }
            if client.is_complete() && server.is_complete() && c2s.is_none() && s2c.is_none() {
                break;
            }
        }

        assert!(client.is_complete());
        assert!(server.is_complete());

        // Verify strict peer fingerprint pinning
        client.verify_peer_fingerprint(&server_fp).unwrap();
        server.verify_peer_fingerprint(&client_fp).unwrap();
        assert!(client.verify_peer_fingerprint("00:11:22").is_err());

        // Verify exported SRTP keys match symmetrically
        let ck = client.export_srtp_keys().unwrap();
        let sk = server.export_srtp_keys().unwrap();
        assert_eq!(ck.local_master_key, sk.remote_master_key);
        assert_eq!(ck.remote_master_key, sk.local_master_key);
        assert_eq!(ck.local_master_salt, sk.remote_master_salt);
        assert_eq!(ck.remote_master_salt, sk.local_master_salt);

        // Verify encrypted DTLS control channel roundtrip
        let wire = client.encrypt_control_datagram(b"sync:bpm=128.0").unwrap();
        let (plain, _) = server.decrypt_control_datagram(&wire).unwrap();
        assert_eq!(plain.as_deref(), Some(b"sync:bpm=128.0".as_slice()));
    }
}
