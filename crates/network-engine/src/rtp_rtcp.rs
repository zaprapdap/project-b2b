// SPDX-License-Identifier: GPL-3.0-or-later
//! RFC 3550 RTP (Opus PT=111) and RTCP Sender/Receiver Report codec for RTT,
//! packet loss, interarrival jitter, and NTP wallclock synchronization.

use b2b_audio_protocol::OPUS_RTP_PAYLOAD_TYPE;
use std::time::{SystemTime, UNIX_EPOCH};

pub const RTCP_PT_SR: u8 = 200;
pub const RTCP_PT_RR: u8 = 201;

/// NTP epoch offset between 1900-01-01 and 1970-01-01 in seconds.
const NTP_UNIX_EPOCH_DELTA: u64 = 2_208_988_800;

/// Current UTC wallclock formatted as RFC 3550 64-bit NTP timestamp `(sec_hi32, frac_lo32)`.
pub fn current_ntp_timestamp() -> (u32, u32) {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let ntp_sec = (dur.as_secs() + NTP_UNIX_EPOCH_DELTA) as u32;
    let ntp_frac = (((dur.subsec_nanos() as u64) << 32) / 1_000_000_000) as u32;
    (ntp_sec, ntp_frac)
}

/// Compact middle 32 bits of 64-bit NTP timestamp used for RTCP LSR/DLSR RTT measurement.
#[inline]
pub fn ntp_compact_32(ntp_sec: u32, ntp_frac: u32) -> u32 {
    ((ntp_sec & 0xFFFF) << 16) | ((ntp_frac >> 16) & 0xFFFF)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RtpPacket {
    pub marker: bool,
    pub payload_type: u8,
    pub seq: u16,
    pub timestamp: u32,
    pub ssrc: u32,
    pub payload: Vec<u8>,
}

impl RtpPacket {
    pub fn new_opus(seq: u16, timestamp: u32, ssrc: u32, payload: Vec<u8>) -> Self {
        Self {
            marker: false,
            payload_type: OPUS_RTP_PAYLOAD_TYPE,
            seq,
            timestamp,
            ssrc,
            payload,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + self.payload.len());
        out.push(0x80); // V=2, P=0, X=0, CC=0
        let b1 = (if self.marker { 0x80 } else { 0 }) | (self.payload_type & 0x7F);
        out.push(b1);
        out.extend_from_slice(&self.seq.to_be_bytes());
        out.extend_from_slice(&self.timestamp.to_be_bytes());
        out.extend_from_slice(&self.ssrc.to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn parse(raw: &[u8]) -> Option<Self> {
        if raw.len() < 12 {
            return None;
        }
        if (raw[0] >> 6) != 2 {
            return None;
        }
        let cc = (raw[0] & 0x0F) as usize;
        let has_ext = (raw[0] & 0x10) != 0;
        let has_pad = (raw[0] & 0x20) != 0;
        let marker = (raw[1] & 0x80) != 0;
        let payload_type = raw[1] & 0x7F;
        let seq = u16::from_be_bytes([raw[2], raw[3]]);
        let timestamp = u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]);
        let ssrc = u32::from_be_bytes([raw[8], raw[9], raw[10], raw[11]]);

        let mut offset = 12 + cc * 4;
        if offset > raw.len() {
            return None;
        }
        if has_ext {
            if offset + 4 > raw.len() {
                return None;
            }
            let ext_words = u16::from_be_bytes([raw[offset + 2], raw[offset + 3]]) as usize;
            offset += 4 + ext_words * 4;
            if offset > raw.len() {
                return None;
            }
        }
        let mut end = raw.len();
        if has_pad && end > offset {
            let pad_len = raw[end - 1] as usize;
            if pad_len <= end - offset {
                end -= pad_len;
            }
        }
        Some(Self {
            marker,
            payload_type,
            seq,
            timestamp,
            ssrc,
            payload: raw[offset..end].to_vec(),
        })
    }
}

/// RFC 3550 RTCP Report Block carried in Sender Reports (SR) and Receiver Reports (RR).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RtcpReportBlock {
    pub source_ssrc: u32,
    /// Fraction of packets lost since last report (0..=255 where 256 = 100%).
    pub fraction_lost: u8,
    pub cumulative_lost: u32,
    pub highest_ext_seq: u32,
    pub jitter_ticks: u32,
    pub lsr: u32,
    pub dlsr: u32,
}

/// RFC 3550 RTCP Sender Report (with optional embedded Receiver Report block).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtcpSenderReport {
    pub sender_ssrc: u32,
    pub ntp_sec: u32,
    pub ntp_frac: u32,
    pub rtp_timestamp: u32,
    pub sender_packet_count: u32,
    pub sender_octet_count: u32,
    pub report_block: Option<RtcpReportBlock>,
}

impl RtcpSenderReport {
    pub fn encode(&self) -> Vec<u8> {
        let rc = if self.report_block.is_some() { 1u8 } else { 0u8 };
        let words_minus_one: u16 = if self.report_block.is_some() { 12 } else { 6 };
        let mut out = Vec::with_capacity((words_minus_one as usize + 1) * 4);
        out.push(0x80 | rc);
        out.push(RTCP_PT_SR);
        out.extend_from_slice(&words_minus_one.to_be_bytes());
        out.extend_from_slice(&self.sender_ssrc.to_be_bytes());
        out.extend_from_slice(&self.ntp_sec.to_be_bytes());
        out.extend_from_slice(&self.ntp_frac.to_be_bytes());
        out.extend_from_slice(&self.rtp_timestamp.to_be_bytes());
        out.extend_from_slice(&self.sender_packet_count.to_be_bytes());
        out.extend_from_slice(&self.sender_octet_count.to_be_bytes());

        if let Some(rb) = self.report_block {
            out.extend_from_slice(&rb.source_ssrc.to_be_bytes());
            let frac_and_cum = ((rb.fraction_lost as u32) << 24) | (rb.cumulative_lost & 0x00FF_FFFF);
            out.extend_from_slice(&frac_and_cum.to_be_bytes());
            out.extend_from_slice(&rb.highest_ext_seq.to_be_bytes());
            out.extend_from_slice(&rb.jitter_ticks.to_be_bytes());
            out.extend_from_slice(&rb.lsr.to_be_bytes());
            out.extend_from_slice(&rb.dlsr.to_be_bytes());
        }
        out
    }

    pub fn parse(raw: &[u8]) -> Option<Self> {
        if raw.len() < 28 || (raw[0] >> 6) != 2 || raw[1] != RTCP_PT_SR {
            return None;
        }
        let rc = raw[0] & 0x1F;
        let sender_ssrc = u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]);
        let ntp_sec = u32::from_be_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let ntp_frac = u32::from_be_bytes([raw[12], raw[13], raw[14], raw[15]]);
        let rtp_timestamp = u32::from_be_bytes([raw[16], raw[17], raw[18], raw[19]]);
        let sender_packet_count = u32::from_be_bytes([raw[20], raw[21], raw[22], raw[23]]);
        let sender_octet_count = u32::from_be_bytes([raw[24], raw[25], raw[26], raw[27]]);

        let report_block = if rc >= 1 && raw.len() >= 52 {
            let source_ssrc = u32::from_be_bytes([raw[28], raw[29], raw[30], raw[31]]);
            let fc = u32::from_be_bytes([raw[32], raw[33], raw[34], raw[35]]);
            Some(RtcpReportBlock {
                source_ssrc,
                fraction_lost: (fc >> 24) as u8,
                cumulative_lost: fc & 0x00FF_FFFF,
                highest_ext_seq: u32::from_be_bytes([raw[36], raw[37], raw[38], raw[39]]),
                jitter_ticks: u32::from_be_bytes([raw[40], raw[41], raw[42], raw[43]]),
                lsr: u32::from_be_bytes([raw[44], raw[45], raw[46], raw[47]]),
                dlsr: u32::from_be_bytes([raw[48], raw[49], raw[50], raw[51]]),
            })
        } else {
            None
        };

        Some(Self {
            sender_ssrc,
            ntp_sec,
            ntp_frac,
            rtp_timestamp,
            sender_packet_count,
            sender_octet_count,
            report_block,
        })
    }
}

/// Compute RTT in milliseconds from RTCP Receiver Report `LSR` and `DLSR` (RFC 3550 §6.4.1).
pub fn compute_rtcp_rtt_ms(now_compact_ntp: u32, lsr: u32, dlsr: u32) -> Option<f32> {
    if lsr == 0 {
        return None;
    }
    let delta = now_compact_ntp.wrapping_sub(lsr).wrapping_sub(dlsr);
    // Guard against wraparound negative values
    if delta > 0x7FFF_FFFF {
        return None;
    }
    let secs = (delta as f64) / 65536.0;
    Some((secs * 1000.0) as f32)
}

/// Distinguish RTCP packets (`PT = 200..=204`) from RTP packets when multiplexed on one UDP port (RFC 5761).
#[inline]
pub fn is_rtcp_packet(raw: &[u8]) -> bool {
    raw.len() >= 2 && (200..=204).contains(&raw[1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtp_and_rtcp_sr_roundtrip_and_rtt_math() {
        let rtp = RtpPacket::new_opus(42, 40_320, 0xCAFE_BABE, vec![1, 2, 3, 4, 5]);
        let enc = rtp.encode();
        let dec = RtpPacket::parse(&enc).unwrap();
        assert_eq!(dec, rtp);

        let sr = RtcpSenderReport {
            sender_ssrc: 0x1122_3344,
            ntp_sec: 3_999_000_000,
            ntp_frac: 0x8000_0000,
            rtp_timestamp: 96_000,
            sender_packet_count: 100,
            sender_octet_count: 35_000,
            report_block: Some(RtcpReportBlock {
                source_ssrc: 0xCAFE_BABE,
                fraction_lost: 13,
                cumulative_lost: 5,
                highest_ext_seq: 105,
                jitter_ticks: 240,
                lsr: 0x1000_0000,
                dlsr: 0x0000_0800, // 0.5 / 16 = 31.25 ms delay
            }),
        };
        let sr_enc = sr.encode();
        assert!(is_rtcp_packet(&sr_enc));
        let sr_dec = RtcpSenderReport::parse(&sr_enc).unwrap();
        assert_eq!(sr_dec, sr);

        // 50 ms RTT + 31.25 ms DLSR = 81.25 ms total = 0x0000_14CD compact ticks
        let now = 0x1000_0000u32.wrapping_add(0x0000_14CD);
        let rtt = compute_rtcp_rtt_ms(now, 0x1000_0000, 0x0000_0800).unwrap();
        assert!((rtt - 50.0).abs() < 0.2, "unexpected RTT: {:.3} ms", rtt);
    }
}
