// SPDX-License-Identifier: GPL-3.0-or-later
//! Real-time callback-safe audio engine primitives for B2B Connect.

pub mod channel_router;
pub mod jitter_buffer;
pub mod metering;
pub mod resampler;
pub mod ring_buffer;
pub mod talkback;

pub use channel_router::ChannelMap;
pub use jitter_buffer::{seq_diff, AdaptiveJitterBuffer, JitterPop};
pub use metering::StereoMeter;
pub use resampler::{ClockDriftController, StereoResampler};
pub use ring_buffer::{spsc_ring_buffer, RingConsumer, RingProducer};
pub use talkback::{
    soft_limit_broadcast_sample, MusicAutoDucker, NoiseGatePreset, TalkbackControls, TalkbackMode,
    VoiceConditioner,
};
