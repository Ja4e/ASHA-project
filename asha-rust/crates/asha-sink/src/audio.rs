// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Audio data structures: the raw PipeWire-facing frame and the ASHA
//! audio packet (`AudioPacket.hh`).

/// Samples per side per 20 ms tick (`RawS16::SAMPLE_COUNT`).
pub const SAMPLE_COUNT: usize = 320;

/// One 20 ms tick of raw audio: 320 s16le samples per side
/// (`samples.l` / `samples.r`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawS16 {
    pub l: [i16; SAMPLE_COUNT],
    pub r: [i16; SAMPLE_COUNT],
}

impl Default for RawS16 {
    fn default() -> Self {
        Self {
            l: [0; SAMPLE_COUNT],
            r: [0; SAMPLE_COUNT],
        }
    }
}

impl RawS16 {
    /// The single-device mono mix, exactly as `Device::SendAudioImpl`:
    /// `((int32_t)l[i] + (int32_t)r[i]) / 2` — C integer division,
    /// truncating toward zero (Rust `/` on i32 has the same semantics).
    /// The result always fits in i16 (input range ±65535 / 2).
    pub fn mono_mix(&self) -> [i16; SAMPLE_COUNT] {
        let mut out = [0i16; SAMPLE_COUNT];
        for (o, (l, r)) in out.iter_mut().zip(self.l.iter().zip(self.r.iter())) {
            *o = ((*l as i32 + *r as i32) / 2) as i16;
        }
        out
    }
}

/// One ASHA audio frame on the L2CAP CoC: 1 sequence byte + 160 G.722
/// code bytes = 161 bytes (`AudioPacket`, `#pragma pack`,
/// `static_assert(sizeof(packet) == 161)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioPacket {
    pub seq: u8,
    pub data: [u8; AudioPacket::PAYLOAD_BYTES],
}

pub const AUDIO_PACKET_FRAME_BYTES: usize = 1 + AudioPacket::PAYLOAD_BYTES;

impl Default for AudioPacket {
    fn default() -> Self {
        Self {
            seq: 0,
            data: [0; Self::PAYLOAD_BYTES],
        }
    }
}

impl AudioPacket {
    pub const PAYLOAD_BYTES: usize = 160;
    pub const FRAME_BYTES: usize = AUDIO_PACKET_FRAME_BYTES;

    /// Serialize to the on-wire layout: `seq` first, then the payload
    /// (`memcpy(&packet)` of the packed C struct).
    pub fn to_frame(&self) -> [u8; Self::FRAME_BYTES] {
        let mut out = [0u8; Self::FRAME_BYTES];
        out[0] = self.seq;
        out[1..].copy_from_slice(&self.data);
        out
    }

    /// Parse the packed C layout.
    pub fn from_frame(frame: &[u8]) -> Option<Self> {
        if frame.len() != Self::FRAME_BYTES {
            return None;
        }
        let mut data = [0u8; Self::PAYLOAD_BYTES];
        data.copy_from_slice(&frame[1..]);
        Some(Self {
            seq: frame[0],
            data,
        })
    }
}

/// Result of writing one audio frame to a side (`Side::WriteStatus`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteStatus {
    WriteOk,
    Disconnected,
    BufferFull,
    NotReady,
    Truncated,
    Oversized,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_layout_matches_the_packed_c_struct() {
        let p = AudioPacket {
            seq: 0xAB,
            data: {
                let mut d = [0u8; 160];
                for (i, b) in d.iter_mut().enumerate() {
                    *b = i as u8;
                }
                d
            },
        };
        let f = p.to_frame();
        assert_eq!(f.len(), 161);
        assert_eq!(f[0], 0xAB, "seq is the first byte of the C struct");
        assert_eq!(&f[1..12], &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
        assert_eq!(AudioPacket::from_frame(&f), Some(p));
        assert_eq!(AudioPacket::from_frame(&f[..160]), None);
    }

    #[test]
    fn mono_mix_truncates_toward_zero_like_c() {
        let mut s = RawS16::default();
        s.l[0] = 3;
        s.r[0] = 4; // 7/2 = 3
        s.l[1] = -3;
        s.r[1] = -4; // -7/2 = -3 (toward zero, not -4)
        s.l[2] = 32767;
        s.r[2] = 32767; // 65534/2 = 32767
        s.l[3] = -32768;
        s.r[3] = -32768; // -65536/2 = -32768
        s.l[4] = 32767;
        s.r[4] = -32768; // -1/2 = 0
        let m = s.mono_mix();
        assert_eq!(m[0], 3);
        assert_eq!(m[1], -3);
        assert_eq!(m[2], 32767);
        assert_eq!(m[3], -32768);
        assert_eq!(m[4], 0);
    }
}
