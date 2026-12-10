// SPDX-License-Identifier: GPL-3.0-or-later
//! Safe Rust bindings to OpenSSL 3/4 crypto primitives, DTLS 1.2 + `use_srtp` handshakes
//! (with discrete MTU-safe datagram queues and timeout retransmits), and real TLS 1.2/1.3
//! streams for `wss://` signaling.

use std::ffi::{c_char, c_int, CStr, CString};
use std::fmt;
use std::io::{self, Read, Write};
use std::path::Path;
use std::ptr;

#[repr(C)]
struct B2BAesCtrCtxRaw {
    _private: [u8; 0],
}

#[repr(C)]
struct B2BDtlsRaw {
    _private: [u8; 0],
}

#[repr(C)]
struct B2BTlsRaw {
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
    fn b2b_aes_ctx_new(key: *const u8) -> *mut B2BAesCtrCtxRaw;
    fn b2b_aes_ctx_crypt(
        c: *mut B2BAesCtrCtxRaw,
        iv: *const u8,
        input: *const u8,
        len: usize,
        output: *mut u8,
    ) -> c_int;
    fn b2b_aes_ctx_free(c: *mut B2BAesCtrCtxRaw);
    fn b2b_aes_128_ctr(
        key: *const u8,
        iv: *const u8,
        input: *const u8,
        len: usize,
        output: *mut u8,
    ) -> c_int;

    fn b2b_dtls_new(is_server: c_int, fingerprint_out: *mut c_char, fp_cap: usize) -> *mut B2BDtlsRaw;
    fn b2b_dtls_abort(d: *mut B2BDtlsRaw);
    fn b2b_dtls_pop_tx_datagram(
        d: *mut B2BDtlsRaw,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
    fn b2b_dtls_step(d: *mut B2BDtlsRaw, in_pkt: *const u8, in_len: usize) -> c_int;
    fn b2b_dtls_get_timeout_ms(d: *mut B2BDtlsRaw) -> c_int;
    fn b2b_dtls_handle_timeout(d: *mut B2BDtlsRaw) -> c_int;
    fn b2b_dtls_peer_fingerprint(d: *mut B2BDtlsRaw, fp_out: *mut c_char, fp_cap: usize) -> c_int;
    fn b2b_dtls_export_srtp_keys(d: *mut B2BDtlsRaw, out: *mut u8) -> c_int;
    fn b2b_dtls_send_app(d: *mut B2BDtlsRaw, plain: *const u8, plain_len: usize) -> c_int;
    fn b2b_dtls_recv_app(
        d: *mut B2BDtlsRaw,
        in_dgram: *const u8,
        in_len: usize,
        plain_out: *mut u8,
        plain_cap: usize,
        plain_len: *mut usize,
    ) -> c_int;
    fn b2b_dtls_free(d: *mut B2BDtlsRaw);

    fn b2b_tls_client_new(host: *const c_char, ca_file: *const c_char) -> *mut B2BTlsRaw;
    fn b2b_tls_server_new_ephemeral(
        cn: *const c_char,
        san_ext: *const c_char,
        cert_pem_out: *mut c_char,
        cert_pem_cap: usize,
    ) -> *mut B2BTlsRaw;
    fn b2b_tls_feed_net(t: *mut B2BTlsRaw, input: *const u8, in_len: usize) -> c_int;
    fn b2b_tls_drain_net(
        t: *mut B2BTlsRaw,
        out: *mut u8,
        out_cap: usize,
        out_len: *mut usize,
    ) -> c_int;
    fn b2b_tls_handshake(t: *mut B2BTlsRaw) -> c_int;
    fn b2b_tls_write_app(t: *mut B2BTlsRaw, buf: *const u8, len: usize) -> c_int;
    fn b2b_tls_read_app(t: *mut B2BTlsRaw, buf: *mut u8, cap: usize) -> c_int;
    fn b2b_tls_free(t: *mut B2BTlsRaw);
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
    if buf.is_empty() {
        return Ok(());
    }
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

pub fn sha1(data: &[u8]) -> Result<[u8; 20], CryptoError> {
    let mut out = [0u8; 20];
    let rc = unsafe { b2b_sha1(data.as_ptr(), data.len(), out.as_mut_ptr()) };
    if rc == 0 {
        Ok(out)
    } else {
        Err(CryptoError("OpenSSL SHA-1 failed".into()))
    }
}

pub fn sha256(data: &[u8]) -> Result<[u8; 32], CryptoError> {
    let mut out = [0u8; 32];
    let rc = unsafe { b2b_sha256(data.as_ptr(), data.len(), out.as_mut_ptr()) };
    if rc == 0 {
        Ok(out)
    } else {
        Err(CryptoError("OpenSSL SHA-256 failed".into()))
    }
}

pub fn md5(data: &[u8]) -> Result<[u8; 16], CryptoError> {
    let mut out = [0u8; 16];
    let rc = unsafe { b2b_md5(data.as_ptr(), data.len(), out.as_mut_ptr()) };
    if rc == 0 {
        Ok(out)
    } else {
        Err(CryptoError("OpenSSL MD5 failed".into()))
    }
}

pub fn hmac_sha1(key: &[u8], data: &[u8]) -> Result<[u8; 20], CryptoError> {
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
    if rc == 0 {
        Ok(out)
    } else {
        Err(CryptoError("OpenSSL HMAC-SHA1 failed".into()))
    }
}

/// Reusable AES-128-CTR context avoiding per-packet `EVP_CIPHER_CTX` heap allocations.
pub struct Aes128CtrCtx {
    raw: *mut B2BAesCtrCtxRaw,
}

unsafe impl Send for Aes128CtrCtx {}

impl Aes128CtrCtx {
    pub fn new(key: &[u8; 16]) -> Result<Self, CryptoError> {
        let raw = unsafe { b2b_aes_ctx_new(key.as_ptr()) };
        if raw.is_null() {
            return Err(CryptoError("failed to allocate OpenSSL AES-128-CTR context".into()));
        }
        Ok(Self { raw })
    }

    pub fn crypt_into(&mut self, iv: &[u8; 16], input: &[u8], output: &mut [u8]) -> Result<(), CryptoError> {
        if output.len() < input.len() {
            return Err(CryptoError("AES-128-CTR output buffer too small".into()));
        }
        if input.is_empty() {
            return Ok(());
        }
        let rc = unsafe {
            b2b_aes_ctx_crypt(
                self.raw,
                iv.as_ptr(),
                input.as_ptr(),
                input.len(),
                output.as_mut_ptr(),
            )
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(CryptoError("OpenSSL AES-128-CTR crypt failed".into()))
        }
    }
}

impl Drop for Aes128CtrCtx {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { b2b_aes_ctx_free(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}

pub fn aes_128_ctr(key: &[u8; 16], iv: &[u8; 16], input: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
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

/// Output of advancing a DTLS 1.2 handshake step: zero or more discrete MTU-1200 UDP datagrams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DtlsStepStatus {
    InProgress(Vec<Vec<u8>>),
    Complete(Vec<Vec<u8>>),
}

/// Non-blocking DTLS 1.2 + `use_srtp` peer session over portable datagram-queue BIOs.
pub struct DtlsSession {
    raw: *mut B2BDtlsRaw,
    role: DtlsRole,
    local_fingerprint: String,
    handshake_complete: bool,
    aborted: bool,
}

unsafe impl Send for DtlsSession {}

impl DtlsSession {
    pub fn new(role: DtlsRole) -> Result<Self, CryptoError> {
        let mut fp_buf = [0 as c_char; 128];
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
            aborted: false,
        })
    }

    pub fn role(&self) -> DtlsRole {
        self.role
    }

    pub fn local_fingerprint(&self) -> &str {
        &self.local_fingerprint
    }

    pub fn is_complete(&self) -> bool {
        self.handshake_complete && !self.aborted
    }

    pub fn is_aborted(&self) -> bool {
        self.aborted
    }

    /// Permanently invalidate this DTLS session (e.g., on SDP fingerprint MITM mismatch).
    pub fn abort(&mut self) {
        self.aborted = true;
        self.handshake_complete = false;
        if !self.raw.is_null() {
            unsafe { b2b_dtls_abort(self.raw) };
        }
    }

    fn drain_tx_datagrams(&mut self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let mut len = 0usize;
            let rc = unsafe { b2b_dtls_pop_tx_datagram(self.raw, buf.as_mut_ptr(), buf.len(), &mut len) };
            if rc == 1 && len > 0 {
                out.push(buf[..len].to_vec());
            } else {
                break;
            }
        }
        out
    }

    pub fn step(&mut self, incoming: Option<&[u8]>) -> Result<DtlsStepStatus, CryptoError> {
        if self.aborted {
            return Err(CryptoError("DTLS session aborted".into()));
        }
        let (in_ptr, in_len) = match incoming {
            Some(b) if !b.is_empty() => (b.as_ptr(), b.len()),
            _ => (ptr::null(), 0),
        };
        let rc = unsafe { b2b_dtls_step(self.raw, in_ptr, in_len) };
        let datagrams = self.drain_tx_datagrams();
        match rc {
            1 => {
                self.handshake_complete = true;
                Ok(DtlsStepStatus::Complete(datagrams))
            }
            0 => Ok(DtlsStepStatus::InProgress(datagrams)),
            _ => Err(CryptoError("DTLS 1.2 handshake failed".into())),
        }
    }

    /// Remaining milliseconds on OpenSSL's DTLS retransmit timer, if active.
    pub fn timeout_ms(&self) -> Option<u64> {
        if self.aborted || self.handshake_complete {
            return None;
        }
        let ms = unsafe { b2b_dtls_get_timeout_ms(self.raw) };
        if ms >= 0 {
            Some(ms as u64)
        } else {
            None
        }
    }

    /// Trigger OpenSSL DTLS timeout retransmission if expired; returns discrete datagrams to resend.
    pub fn poll_timeout(&mut self) -> Result<Vec<Vec<u8>>, CryptoError> {
        if self.aborted {
            return Err(CryptoError("DTLS session aborted".into()));
        }
        if self.handshake_complete {
            return Ok(Vec::new());
        }
        let rc = unsafe { b2b_dtls_handle_timeout(self.raw) };
        if rc < 0 {
            return Err(CryptoError("DTLS handshake retransmit timeout exceeded".into()));
        }
        Ok(self.drain_tx_datagrams())
    }

    pub fn peer_fingerprint(&self) -> Result<String, CryptoError> {
        if self.aborted {
            return Err(CryptoError("DTLS session aborted".into()));
        }
        let mut fp_buf = [0 as c_char; 128];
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
        if self.aborted || !self.handshake_complete {
            return Err(CryptoError("DTLS handshake not completed or aborted".into()));
        }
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

    pub fn encrypt_control_datagram(&mut self, plaintext: &[u8]) -> Result<Vec<Vec<u8>>, CryptoError> {
        if self.aborted || !self.handshake_complete {
            return Err(CryptoError("DTLS control channel unavailable (not verified/aborted)".into()));
        }
        let rc = unsafe { b2b_dtls_send_app(self.raw, plaintext.as_ptr(), plaintext.len()) };
        if rc != 0 {
            return Err(CryptoError("DTLS control encrypt failed".into()));
        }
        let out = self.drain_tx_datagrams();
        if out.is_empty() {
            return Err(CryptoError("DTLS control encrypt produced no datagram".into()));
        }
        Ok(out)
    }

    pub fn decrypt_control_datagram(
        &mut self,
        datagram: &[u8],
    ) -> Result<(Option<Vec<u8>>, Vec<Vec<u8>>), CryptoError> {
        if self.aborted || !self.handshake_complete {
            return Err(CryptoError("DTLS control channel unavailable (not verified/aborted)".into()));
        }
        let mut plain = vec![0u8; 4096];
        let mut plain_len = 0usize;
        let rc = unsafe {
            b2b_dtls_recv_app(
                self.raw,
                datagram.as_ptr(),
                datagram.len(),
                plain.as_mut_ptr(),
                plain.len(),
                &mut plain_len,
            )
        };
        let replies = self.drain_tx_datagrams();
        match rc {
            1 => {
                plain.truncate(plain_len);
                Ok((Some(plain), replies))
            }
            0 => Ok((None, replies)),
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

/* ---------------- Real TLS 1.2/1.3 Client & Test Server Streams (for wss://) ---------------- */

fn tls_drain_to_wire<W: Write>(raw: *mut B2BTlsRaw, wire: &mut W) -> io::Result<()> {
    let mut out = [0u8; 4096];
    loop {
        let mut out_len = 0usize;
        let rc = unsafe { b2b_tls_drain_net(raw, out.as_mut_ptr(), out.len(), &mut out_len) };
        if rc < 0 {
            return Err(io::Error::new(io::ErrorKind::Other, "OpenSSL TLS drain error"));
        }
        if rc == 0 || out_len == 0 {
            break;
        }
        wire.write_all(&out[..out_len])?;
    }
    Ok(())
}

fn tls_complete_handshake<S: Read + Write>(raw: *mut B2BTlsRaw, stream: &mut S) -> io::Result<()> {
    let mut net_buf = [0u8; 4096];
    for _ in 0..256 {
        let rc = unsafe { b2b_tls_handshake(raw) };
        tls_drain_to_wire(raw, stream)?;
        stream.flush()?;
        if rc == 1 {
            return Ok(());
        }
        if rc < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "TLS 1.2/1.3 handshake or peer certificate verification failed",
            ));
        }
        let n = stream.read(&mut net_buf)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF during TLS handshake",
            ));
        }
        let fed = unsafe { b2b_tls_feed_net(raw, net_buf.as_ptr(), n) };
        if fed <= 0 {
            return Err(io::Error::new(io::ErrorKind::Other, "TLS BIO feed failed"));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "TLS handshake exceeded maximum round-trips",
    ))
}

/// Real OpenSSL TLS 1.2/1.3 client stream with SNI, hostname/IP verification, and CA validation.
pub struct TlsClientStream<S: Read + Write> {
    raw: *mut B2BTlsRaw,
    inner: S,
    net_buf: [u8; 4096],
}

unsafe impl<S: Read + Write + Send> Send for TlsClientStream<S> {}

impl<S: Read + Write> TlsClientStream<S> {
    /// Wrap `inner` in a verified TLS 1.2/1.3 client session for `host`.
    /// If `ca_file` is `None`, system root certificates (including Windows ROOT store) are used.
    pub fn connect(mut inner: S, host: &str, ca_file: Option<&Path>) -> io::Result<Self> {
        let host_c = CString::new(host)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "TLS host contains NUL byte"))?;
        let ca_c = match ca_file {
            Some(p) => {
                let s = p.to_str().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "TLS CA path is not valid UTF-8")
                })?;
                Some(CString::new(s).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "TLS CA path contains NUL byte")
                })?)
            }
            None => None,
        };
        let ca_ptr = ca_c.as_ref().map(|c| c.as_ptr()).unwrap_or(ptr::null());
        let raw = unsafe { b2b_tls_client_new(host_c.as_ptr(), ca_ptr) };
        if raw.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("failed to initialize OpenSSL TLS client context for '{}'", host),
            ));
        }
        if let Err(e) = tls_complete_handshake(raw, &mut inner) {
            unsafe { b2b_tls_free(raw) };
            return Err(e);
        }
        Ok(Self {
            raw,
            inner,
            net_buf: [0u8; 4096],
        })
    }

    pub fn get_ref(&self) -> &S {
        &self.inner
    }

    pub fn get_mut(&mut self) -> &mut S {
        &mut self.inner
    }
}

impl<S: Read + Write> Read for TlsClientStream<S> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let rc = unsafe { b2b_tls_read_app(self.raw, buf.as_mut_ptr(), buf.len()) };
            let _ = tls_drain_to_wire(self.raw, &mut self.inner);
            if rc > 0 {
                return Ok(rc as usize);
            }
            if rc == -2 {
                return Ok(0);
            }
            if rc < 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "TLS read error"));
            }
            // rc == 0 => WANT_READ/WANT_WRITE: read more ciphertext from underlying transport
            let n = self.inner.read(&mut self.net_buf)?;
            if n == 0 {
                return Ok(0);
            }
            let fed = unsafe { b2b_tls_feed_net(self.raw, self.net_buf.as_ptr(), n) };
            if fed <= 0 {
                return Err(io::Error::new(io::ErrorKind::Other, "TLS feed error"));
            }
        }
    }
}

impl<S: Read + Write> Write for TlsClientStream<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut total = 0usize;
        while total < buf.len() {
            let chunk = &buf[total..];
            let rc = unsafe { b2b_tls_write_app(self.raw, chunk.as_ptr(), chunk.len()) };
            tls_drain_to_wire(self.raw, &mut self.inner)?;
            if rc > 0 {
                total += rc as usize;
                break;
            }
            if rc < 0 {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "TLS write error"));
            }
            // WANT_READ during TLS renegotiation/key update
            let n = self.inner.read(&mut self.net_buf)?;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "EOF during TLS write",
                ));
            }
            let _ = unsafe { b2b_tls_feed_net(self.raw, self.net_buf.as_ptr(), n) };
        }
        Ok(total)
    }

    fn flush(&mut self) -> io::Result<()> {
        tls_drain_to_wire(self.raw, &mut self.inner)?;
        self.inner.flush()
    }
}

impl<S: Read + Write> Drop for TlsClientStream<S> {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { b2b_tls_free(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}

/// Ephemeral self-signed TLS 1.2/1.3 server acceptor (used for automated offline `wss://` tests).
pub struct TlsTestServerAcceptor {
    raw: *mut B2BTlsRaw,
    cert_pem: String,
}

unsafe impl Send for TlsTestServerAcceptor {}

impl TlsTestServerAcceptor {
    pub fn new_ephemeral(cn: &str, san_ext: &str) -> io::Result<Self> {
        let cn_c = CString::new(cn)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid CN"))?;
        let san_c = CString::new(san_ext)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid SAN"))?;
        let mut pem_buf = [0 as c_char; 4096];
        let raw = unsafe {
            b2b_tls_server_new_ephemeral(
                cn_c.as_ptr(),
                san_c.as_ptr(),
                pem_buf.as_mut_ptr(),
                pem_buf.len(),
            )
        };
        if raw.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::Other,
                "failed to create ephemeral TLS server context",
            ));
        }
        let cert_pem = unsafe {
            CStr::from_ptr(pem_buf.as_ptr())
                .to_string_lossy()
                .into_owned()
        };
        Ok(Self { raw, cert_pem })
    }

    pub fn cert_pem(&self) -> &str {
        &self.cert_pem
    }

    pub fn accept<S: Read + Write>(mut self, mut inner: S) -> io::Result<TlsClientStream<S>> {
        let raw = self.raw;
        self.raw = ptr::null_mut();
        if let Err(e) = tls_complete_handshake(raw, &mut inner) {
            unsafe { b2b_tls_free(raw) };
            return Err(e);
        }
        Ok(TlsClientStream {
            raw,
            inner,
            net_buf: [0u8; 4096],
        })
    }
}

impl Drop for TlsTestServerAcceptor {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { b2b_tls_free(self.raw) };
            self.raw = ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    #[test]
    fn dtls_1_2_use_srtp_handshake_pinning_abort_and_key_export() {
        let mut client = DtlsSession::new(DtlsRole::Client).unwrap();
        let mut server = DtlsSession::new(DtlsRole::Server).unwrap();
        let client_fp = client.local_fingerprint().to_string();
        let server_fp = server.local_fingerprint().to_string();
        assert_eq!(client_fp.len(), 95); // 32 bytes * 2 hex + 31 colons

        let mut c2s: VecDeque<Vec<u8>> = VecDeque::new();
        let mut s2c: VecDeque<Vec<u8>> = VecDeque::new();

        // Kick off client flight
        match client.step(None).unwrap() {
            DtlsStepStatus::InProgress(pkts) | DtlsStepStatus::Complete(pkts) => {
                for p in pkts {
                    assert!(p.len() <= 1250, "DTLS datagram must respect MTU");
                    c2s.push_back(p);
                }
            }
        }

        for _ in 0..40 {
            if let Some(pkt) = c2s.pop_front() {
                match server.step(Some(&pkt)).unwrap() {
                    DtlsStepStatus::InProgress(pkts) | DtlsStepStatus::Complete(pkts) => {
                        for p in pkts {
                            assert!(p.len() <= 1250);
                            s2c.push_back(p);
                        }
                    }
                }
            }
            if let Some(pkt) = s2c.pop_front() {
                match client.step(Some(&pkt)).unwrap() {
                    DtlsStepStatus::InProgress(pkts) | DtlsStepStatus::Complete(pkts) => {
                        for p in pkts {
                            assert!(p.len() <= 1250);
                            c2s.push_back(p);
                        }
                    }
                }
            }
            if client.is_complete() && server.is_complete() && c2s.is_empty() && s2c.is_empty() {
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
        assert_eq!(wire.len(), 1);
        let (plain, _) = server.decrypt_control_datagram(&wire[0]).unwrap();
        assert_eq!(plain.as_deref(), Some(b"sync:bpm=128.0".as_slice()));

        // Verify abort permanently blocks subsequent control decryption & key export (C6)
        server.abort();
        assert!(!server.is_complete());
        assert!(server.is_aborted());
        assert!(server.decrypt_control_datagram(&wire[0]).is_err());
        assert!(server.export_srtp_keys().is_err());
    }

    #[test]
    fn tls_client_verifies_ca_and_rejects_wrong_hostname() {
        let acceptor = TlsTestServerAcceptor::new_ephemeral("localhost", "DNS:localhost,IP:127.0.0.1").unwrap();
        let ca_path = std::env::temp_dir().join(format!("b2b_test_ca_{}.pem", std::process::id()));
        std::fs::write(&ca_path, acceptor.cert_pem()).unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let srv = thread::spawn(move || {
            let (sock, _) = listener.accept().unwrap();
            let mut tls = acceptor.accept(sock).unwrap();
            let mut buf = [0u8; 32];
            let n = tls.read(&mut buf).unwrap();
            tls.write_all(&buf[..n]).unwrap();
            tls.flush().unwrap();
        });

        let sock = TcpStream::connect(addr).unwrap();
        let mut client = TlsClientStream::connect(sock, "localhost", Some(&ca_path)).unwrap();
        client.write_all(b"hello-wss-tls").unwrap();
        client.flush().unwrap();
        let mut resp = [0u8; 32];
        let n = client.read(&mut resp).unwrap();
        assert_eq!(&resp[..n], b"hello-wss-tls");
        srv.join().unwrap();

        // Wrong hostname MUST fail TLS certificate verification
        let acceptor2 = TlsTestServerAcceptor::new_ephemeral("localhost", "DNS:localhost").unwrap();
        let ca_path2 = std::env::temp_dir().join(format!("b2b_test_ca2_{}.pem", std::process::id()));
        std::fs::write(&ca_path2, acceptor2.cert_pem()).unwrap();
        let listener2 = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr2 = listener2.local_addr().unwrap();
        let srv2 = thread::spawn(move || {
            if let Ok((sock, _)) = listener2.accept() {
                let _ = acceptor2.accept(sock);
            }
        });
        let sock2 = TcpStream::connect(addr2).unwrap();
        let bad = TlsClientStream::connect(sock2, "evil.example.com", Some(&ca_path2));
        assert!(bad.is_err(), "TLS client MUST reject mismatched hostname");
        let _ = srv2.join();

        let _ = std::fs::remove_file(&ca_path);
        let _ = std::fs::remove_file(&ca_path2);
    }
}
