// SPDX-License-Identifier: GPL-3.0-or-later
//! Real-time stereo channel extraction, mono-to-stereo upmixing, and channel mapping
//! for multi-channel DJ controllers (4/6/8-channel interfaces).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelMap {
    pub input_channels: usize,
    pub left_channel: usize,
    pub right_channel: usize,
}

impl ChannelMap {
    pub fn stereo_default() -> Self {
        Self {
            input_channels: 2,
            left_channel: 0,
            right_channel: 1,
        }
    }

    pub fn mono_to_stereo() -> Self {
        Self {
            input_channels: 1,
            left_channel: 0,
            right_channel: 0,
        }
    }

    pub fn stereo_pair(input_channels: usize, left_channel: usize, right_channel: usize) -> Option<Self> {
        if input_channels == 0 || left_channel >= input_channels || right_channel >= input_channels {
            return None;
        }
        Some(Self {
            input_channels,
            left_channel,
            right_channel,
        })
    }

    /// Convert arbitrary interleaved multi-channel PCM into canonical stereo interleaved `f32`.
    /// Sanitizes any non-finite samples to `0.0` so corrupt driver buffers never poison DSP state.
    /// Zero allocations.
    #[inline]
    pub fn convert_to_stereo(&self, src: &[f32], dst_stereo: &mut [f32]) -> usize {
        if self.input_channels == 0 {
            return 0;
        }
        let in_frames = src.len() / self.input_channels;
        let out_frames = (dst_stereo.len() / 2).min(in_frames);
        for f in 0..out_frames {
            let base = f * self.input_channels;
            let l = src[base + self.left_channel];
            let r = src[base + self.right_channel];
            dst_stereo[f * 2] = if l.is_finite() { l } else { 0.0 };
            dst_stereo[f * 2 + 1] = if r.is_finite() { r } else { 0.0 };
        }
        out_frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_channels_2_and_3_from_4ch_dj_controller() {
        let map = ChannelMap::stereo_pair(4, 2, 3).unwrap();
        let src = [0.1, 0.2, 0.8, -0.7, 0.3, 0.4, -0.5, 0.6];
        let mut dst = [0.0f32; 4];
        assert_eq!(map.convert_to_stereo(&src, &mut dst), 2);
        assert_eq!(dst, [0.8, -0.7, -0.5, 0.6]);
    }

    #[test]
    fn sanitizes_nan_and_inf() {
        let map = ChannelMap::stereo_default();
        let src = [f32::NAN, f32::INFINITY, 0.25, -0.25];
        let mut dst = [0.0f32; 4];
        map.convert_to_stereo(&src, &mut dst);
        assert_eq!(dst, [0.0, 0.0, 0.25, -0.25]);
    }
}
