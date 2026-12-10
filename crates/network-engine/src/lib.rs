// SPDX-License-Identifier: GPL-3.0-or-later
//! B2B Connect real-time encrypted network transport engine.
//!
//! Provides RFC 5389/8489 STUN, RFC 8445 ICE, RFC 8656 TURN (coturn REST compatible),
//! OpenSSL 3 DTLS 1.2 + `use_srtp` (RFC 5764), RFC 3711 SRTP/SRTCP with replay protection,
//! RFC 3550 RTP/RTCP telemetry, SDP Offer/Answer, adaptive bitrate, and ICE restart.

pub mod crypto;
pub mod rtp_rtcp;
pub mod sdp;
pub mod srtp;
pub mod stun_ice;
pub mod transport;
pub mod turn;

pub use crypto::{base64_encode, hmac_sha1, random_bytes, random_hex, sha1, sha256};
pub use sdp::{DtlsSetup, SessionDescription};
pub use stun_ice::{CandidateType, IceCandidate};
pub use transport::{
    AdaptiveBitrateController, ConnectionType, NetworkImpairment, NetworkMetrics, PeerTransport,
    TransportError, TransportEvent, TransportState,
};
pub use turn::{mint_coturn_credentials, EphemeralTurnCredentials, TurnAllocation};
