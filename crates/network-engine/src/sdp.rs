// SPDX-License-Identifier: GPL-3.0-or-later
//! RFC 4566 / RFC 8829 SDP Offer/Answer builder and parser for stereo Opus WebRTC audio.

use crate::stun_ice::IceCandidate;
use b2b_audio_protocol::OPUS_RTP_PAYLOAD_TYPE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DtlsSetup {
    Actpass,
    Active,
    Passive,
}

impl DtlsSetup {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Actpass => "actpass",
            Self::Active => "active",
            Self::Passive => "passive",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim() {
            "actpass" => Some(Self::Actpass),
            "active" => Some(Self::Active),
            "passive" => Some(Self::Passive),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionDescription {
    pub ice_ufrag: String,
    pub ice_pwd: String,
    pub fingerprint_sha256: String,
    pub setup: DtlsSetup,
    pub max_average_bitrate: u32,
    pub ssrc: u32,
    pub candidates: Vec<IceCandidate>,
}

impl SessionDescription {
    pub fn to_sdp(&self) -> String {
        let mut lines = vec![
            "v=0".to_string(),
            format!("o=- {} 2 IN IP4 127.0.0.1", self.ssrc),
            "s=B2B Connect Audio Session".to_string(),
            "t=0 0".to_string(),
            "a=group:BUNDLE 0".to_string(),
            format!("m=audio 9 UDP/TLS/RTP/SAVPF {}", OPUS_RTP_PAYLOAD_TYPE),
            "c=IN IP4 0.0.0.0".to_string(),
            "a=mid:0".to_string(),
            "a=sendrecv".to_string(),
            "a=rtcp-mux".to_string(),
            format!("a=ice-ufrag:{}", self.ice_ufrag),
            format!("a=ice-pwd:{}", self.ice_pwd),
            format!("a=fingerprint:sha-256 {}", self.fingerprint_sha256),
            format!("a=setup:{}", self.setup.as_str()),
            format!("a=rtpmap:{} opus/48000/2", OPUS_RTP_PAYLOAD_TYPE),
            format!(
                "a=fmtp:{} minptime=10;stereo=1;sprop-stereo=1;useinbandfec=1;maxaveragebitrate={}",
                OPUS_RTP_PAYLOAD_TYPE, self.max_average_bitrate
            ),
            format!("a=ssrc:{} cname:b2b-connect", self.ssrc),
        ];
        for c in &self.candidates {
            lines.push(format!("a={}", c.to_sdp_line()));
        }
        lines.join("\r\n") + "\r\n"
    }

    pub fn parse(sdp: &str) -> Result<Self, String> {
        let mut ice_ufrag = None;
        let mut ice_pwd = None;
        let mut fingerprint_sha256 = None;
        let mut setup = DtlsSetup::Actpass;
        let mut max_average_bitrate = 160_000u32;
        let mut ssrc = 0u32;
        let mut candidates = Vec::new();

        for raw_line in sdp.lines() {
            let line = raw_line.trim();
            if let Some(v) = line.strip_prefix("a=ice-ufrag:") {
                ice_ufrag = Some(v.trim().to_string());
            } else if let Some(v) = line.strip_prefix("a=ice-pwd:") {
                ice_pwd = Some(v.trim().to_string());
            } else if let Some(v) = line.strip_prefix("a=fingerprint:sha-256 ") {
                fingerprint_sha256 = Some(v.trim().to_ascii_uppercase());
            } else if let Some(v) = line.strip_prefix("a=setup:") {
                if let Some(s) = DtlsSetup::from_str(v) {
                    setup = s;
                }
            } else if let Some(v) = line.strip_prefix("a=fmtp:") {
                for kv in v.split(';') {
                    if let Some(br) = kv.trim().strip_prefix("maxaveragebitrate=") {
                        if let Ok(parsed) = br.parse::<u32>() {
                            max_average_bitrate = parsed;
                        }
                    }
                }
            } else if let Some(v) = line.strip_prefix("a=ssrc:") {
                if let Some(first) = v.split_whitespace().next() {
                    if let Ok(parsed) = first.parse::<u32>() {
                        ssrc = parsed;
                    }
                }
            } else if line.starts_with("a=candidate:") {
                if let Some(c) = IceCandidate::from_sdp_line(line) {
                    candidates.push(c);
                }
            }
        }

        Ok(Self {
            ice_ufrag: ice_ufrag.ok_or("SDP missing a=ice-ufrag")?,
            ice_pwd: ice_pwd.ok_or("SDP missing a=ice-pwd")?,
            fingerprint_sha256: fingerprint_sha256.ok_or("SDP missing a=fingerprint:sha-256")?,
            setup,
            max_average_bitrate,
            ssrc,
            candidates,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stun_ice::CandidateType;

    #[test]
    fn sdp_offer_roundtrip_preserves_ice_dtls_and_opus_params() {
        let offer = SessionDescription {
            ice_ufrag: "ufrag1234".into(),
            ice_pwd: "password1234567890123456".into(),
            fingerprint_sha256: "AA:BB:CC:DD".into(),
            setup: DtlsSetup::Actpass,
            max_average_bitrate: 288_000,
            ssrc: 0x1234_5678,
            candidates: vec![IceCandidate::new(
                CandidateType::Host,
                "127.0.0.1:45000".parse().unwrap(),
                None,
            )],
        };
        let raw = offer.to_sdp();
        let parsed = SessionDescription::parse(&raw).unwrap();
        assert_eq!(parsed.ice_ufrag, offer.ice_ufrag);
        assert_eq!(parsed.ice_pwd, offer.ice_pwd);
        assert_eq!(parsed.fingerprint_sha256, offer.fingerprint_sha256);
        assert_eq!(parsed.max_average_bitrate, 288_000);
        assert_eq!(parsed.candidates.len(), 1);
    }
}
