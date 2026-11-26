// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Bit-exact Rust port of the bundled G.722 encoder
//! (`g722/g722_encode.c`, SpanDSP-derived, locally modified).
//!
//! # What was ported (verified against the actual source, not upstream)
//!
//! The bundled reference is SpanDSP's G.722 encoder with local
//! modifications that change its behavior versus upstream:
//!
//! * `PACKED_OUTPUT` is **hardcoded to 0** — the bit-packing path is
//!   compiled out. The encoder emits exactly ONE byte per input sample
//!   PAIR (the 8-bit code `(ihigh << 6) | ilow`), regardless of the
//!   `G722_PACKED` option the caller passes.
//! * `BITS_PER_SAMPLE` is **hardcoded to 8** — the 48/56 kbps shift
//!   variants (`>> 1`, `>> 2`) are compiled out. `g722_encode_init`'s
//!   `rate` argument only sets the (now unused) `bits_per_sample` field.
//! * `g722_encode_init` ignores its `options` argument entirely (it never
//!   reads it), so `G722_SAMPLE_RATE_8000` / `G722_PACKED` /
//!   `G722_FORMAT_DAC12` have no effect on the encoder.
//! * `RUN_LIKE_REFERENCE_G722` is commented out — no input limiting.
//! * `G722_SUPPORT_MALLOC` is not defined — callers own the state.
//!
//! The DECODER declared in `g722_enc_dec.h` (`g722_decode_init` /
//! `g722_decode` / `g722_decode_release`) is **not implemented anywhere
//! in the bundled project** — only the header declaration exists. The
//! hearing-aid device decodes the stream. Nothing was invented to fill
//! that gap: this crate is an encoder port, matching the reference.
//!
//! # Arithmetic fidelity
//!
//! All C `int` math is 32-bit signed integer math here (`i32`), with the
//! same arithmetic right shifts (Rust `>>` on signed is arithmetic, like
//! gcc/clang on the C reference). No floating point anywhere. Every
//! product stays within `i32` (largest: QMF accumulation and the
//! `b[i]*32640` term, bounded by the saturate chain — see the
//! differential test). `saturate()` is the C cast-compare idiom,
//! equivalent to clamping to `[-32768, 32767]`.
//!
//! # ASHA integration facts (derived from the actual sink code)
//!
//! * Input: 16 kHz s16le; `RawS16::SAMPLE_COUNT = 320` samples per side
//!   per 20 ms tick; `g722_encode(state, out, samples, 320)` per side.
//! * Output: 320 samples → **160 bytes** (one code byte per sample pair),
//!   filling `AudioPacket::data[160]`; the 161-byte L2CAP frame is
//!   `seq + data` (`Side::WriteAudioFrame`, static_assert 161).
//! * One independent encoder state per ear (`m_state_left/right`), both
//!   initialized with rate 64000 — state persists across packets.
//! * Single-device mode mixes `(l + r) / 2` (C integer division,
//!   truncating toward zero) BEFORE encoding; that mixing lives in the
//!   application (`Device.cxx`), not in the codec.
//!
//! # Deviation from the C reference (documented, not silent)
//!
//! For an ODD input length the C loop reads one sample past the buffer
//! (undefined behavior — flagged by the C source's own TODO). This port
//! consumes only complete sample pairs and leaves a trailing odd sample
//! unconsumed. Every real call site uses even lengths (320).

/// Rate for `Encoder::new` (mirrors `g722_encode_init`'s `rate`
/// argument: 48000 → 6 bits, 56000 → 7, anything else → 8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderRate {
    bits_per_sample: u8,
}

impl EncoderRate {
    pub const RATE_64000: EncoderRate = EncoderRate { bits_per_sample: 8 };
    pub const RATE_56000: EncoderRate = EncoderRate { bits_per_sample: 7 };
    pub const RATE_48000: EncoderRate = EncoderRate { bits_per_sample: 6 };

    /// The `bits_per_sample` field the C init would record (8 for 64000
    /// and any unrecognized rate, 7 for 56000, 6 for 48000). With the
    /// local `PACKED_OUTPUT 0` / `BITS_PER_SAMPLE 8` modifications this
    /// field never influences the encoded bytes.
    pub fn bits_per_sample(self) -> u8 {
        self.bits_per_sample
    }
}

/// One predictor band (`g722_band_t`). All values are the same `int`
/// fields as the C struct; `bp` is the pending `b` update (UPZERO),
/// `ap` the pending `a` update.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Band {
    pub s: i32,
    pub sp: i32,
    pub sz: i32,
    pub r: [i32; 3],
    pub a: [i32; 3],
    pub ap: [i32; 3],
    pub p: [i32; 3],
    pub d: [i32; 7],
    pub b: [i32; 7],
    pub bp: [i32; 7],
    pub nb: i32,
    pub det: i32,
}

/// The observable encoder state, matching `g722_encode_state_t` field
/// for field (the unused packed-buffer counters are omitted; the C
/// `itu_test_mode` is always 0 after init and unreachable, also
/// omitted). `state_dump()` exposes this for differential verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncoderState {
    pub bits_per_sample: u8,
    /// Signal history for the QMF.
    pub x: [i32; 24],
    pub band: [Band; 2],
}

/// The C `saturate()` helper: cast-compare, equal to clamping.
#[inline(always)]
fn saturate(amp: i32) -> i32 {
    amp.clamp(-32768, 32767)
}

const Q6: [i32; 32] = [
    0, 35, 72, 110, 150, 190, 233, 276, 323, 370, 422, 473, 530, 587, 650, 714, 786, 858, 940,
    1023, 1121, 1219, 1339, 1458, 1612, 1765, 1980, 2195, 2557, 2919, 0, 0,
];
const ILN: [i32; 32] = [
    0, 63, 62, 31, 30, 29, 28, 27, 26, 25, 24, 23, 22, 21, 20, 19, 18, 17, 16, 15, 14, 13, 12, 11,
    10, 9, 8, 7, 6, 5, 4, 0,
];
const ILP: [i32; 32] = [
    0, 61, 60, 59, 58, 57, 56, 55, 54, 53, 52, 51, 50, 49, 48, 47, 46, 45, 44, 43, 42, 41, 40, 39,
    38, 37, 36, 35, 34, 33, 32, 0,
];
const WL: [i32; 8] = [-60, -30, 58, 172, 334, 538, 1198, 3042];
const RL42: [i32; 16] = [0, 7, 6, 5, 4, 3, 2, 1, 7, 6, 5, 4, 3, 2, 1, 0];
const ILB: [i32; 32] = [
    2048, 2093, 2139, 2186, 2233, 2282, 2332, 2383, 2435, 2489, 2543, 2599, 2656, 2714, 2774, 2834,
    2896, 2960, 3025, 3091, 3158, 3228, 3298, 3371, 3444, 3520, 3597, 3676, 3756, 3838, 3922, 4008,
];
const QM4: [i32; 16] = [
    0, -20456, -12896, -8968, -6288, -4240, -2584, -1200, 20456, 12896, 8968, 6288, 4240, 2584,
    1200, 0,
];
const QM2: [i32; 4] = [-7408, -1616, 7408, 1616];
const QMF_COEFFS: [i32; 12] = [3, -11, 12, 32, -210, 951, 3876, -805, 362, -156, 53, -11];
const IHN: [i32; 3] = [0, 1, 0];
const IHP: [i32; 3] = [0, 3, 2];
const WH: [i32; 3] = [0, -214, 798];
const RH2: [i32; 4] = [2, 1, 2, 1];

/// `block4` — the shared predictor update (RECONS, PARREC, UPPOL2,
/// UPPOL1, UPZERO, DELAYA, FILTEP, PREDIC), statement for statement.
fn block4(band: &mut Band, d: i32) {
    // Block 4, RECONS
    band.d[0] = d;
    band.r[0] = saturate(band.s + d);

    // Block 4, PARREC
    band.p[0] = saturate(band.sz + d);

    // Block 4, UPPOL2
    let sg0 = band.p[0] >> 15;
    let sg1 = band.p[1] >> 15;
    let sg2 = band.p[2] >> 15;
    let wd1 = saturate(band.a[1] << 2);

    let mut wd2 = if sg0 == sg1 { -wd1 } else { wd1 };
    if wd2 > 32767 {
        wd2 = 32767;
    }

    let mut ap2 = (wd2 >> 7) + if sg0 == sg2 { 128 } else { -128 };
    ap2 += (band.a[2] * 32512) >> 15;
    // (the C's if/else-if clamp chain — identical semantics)
    band.ap[2] = ap2.clamp(-12288, 12288);

    // Block 4, UPPOL1
    let sg0 = band.p[0] >> 15;
    let sg1 = band.p[1] >> 15;
    let wd1 = if sg0 == sg1 { 192 } else { -192 };
    let wd2 = (band.a[1] * 32640) >> 15;

    let mut ap1 = saturate(wd1 + wd2);
    let wd3 = saturate(15360 - band.ap[2]);
    if ap1 > wd3 {
        ap1 = wd3;
    } else if ap1 < -wd3 {
        ap1 = -wd3;
    }
    band.ap[1] = ap1;

    // Block 4, UPZERO
    // Block 4, FILTEZ
    let wd1 = if d == 0 { 0 } else { 128 };

    let sg0 = d >> 15;
    for i in 1..7 {
        let sgi = band.d[i] >> 15;
        let wd2 = if sgi == sg0 { wd1 } else { -wd1 };
        let wd3 = (band.b[i] * 32640) >> 15;
        band.bp[i] = saturate(wd2 + wd3);
    }

    // Block 4, DELAYA
    let mut sz = 0;
    for i in (1..7).rev() {
        band.d[i] = band.d[i - 1];
        band.b[i] = band.bp[i];
        let bi = band.b[i];
        let wd1 = saturate(band.d[i] + band.d[i]);
        sz += (bi * wd1) >> 15;
    }
    band.sz = sz;

    for i in (1..3).rev() {
        band.r[i] = band.r[i - 1];
        band.p[i] = band.p[i - 1];
        band.a[i] = band.ap[i];
    }

    // Block 4, FILTEP
    let mut wd1 = saturate(band.r[1] + band.r[1]);
    wd1 = (band.a[1] * wd1) >> 15;
    let mut wd2 = saturate(band.r[2] + band.r[2]);
    wd2 = (band.a[2] * wd2) >> 15;
    band.sp = saturate(wd1 + wd2);

    // Block 4, PREDIC
    band.s = saturate(band.sp + band.sz);
}

/// G.722 encoder with persistent state — the port of
/// `g722_encode_state_t` + `g722_encode_init` + `g722_encode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Encoder {
    state: EncoderState,
}

impl Encoder {
    /// `g722_encode_init(s, rate, options)` with caller-owned state.
    /// The C init ignores `options`; so does this one (see crate docs).
    pub fn new(rate: EncoderRate) -> Self {
        let mut state = EncoderState {
            bits_per_sample: rate.bits_per_sample,
            x: [0; 24],
            band: [Band::default(); 2],
        };
        state.band[0].det = 32;
        state.band[1].det = 8;
        Self { state }
    }

    /// A snapshot of the full observable state (differential tests).
    pub fn state_dump(&self) -> &EncoderState {
        &self.state
    }

    /// `g722_encode`: encode `amp` (16 kHz s16) into `g722_data`,
    /// returning the number of bytes written — one byte per complete
    /// sample pair (`len / 2`). State persists across calls.
    ///
    /// Panics if `g722_data` is shorter than `amp.len() / 2`.
    pub fn encode(&mut self, g722_data: &mut [u8], amp: &[i16]) -> usize {
        let pairs = amp.len() / 2;
        assert!(
            g722_data.len() >= pairs,
            "g722_data must hold {} bytes (one per sample pair), got {}",
            pairs,
            g722_data.len()
        );
        let mut g722_bytes = 0;
        // Mirrors the C loop: `for (j = 0; j < len; )` consuming two
        // samples per iteration (complete pairs only — see crate docs).
        let mut j = 0;
        while j + 2 <= amp.len() {
            let (xlow, xhigh) = self.qmf(amp[j], amp[j + 1]);
            j += 2;

            let ilow = {
                let band0 = &mut self.state.band[0];

                // Block 1L, SUBTRA
                let el = saturate(xlow - band0.s);

                // Block 1L, QUANTL
                let wd = if el >= 0 { el } else { -(el + 1) };
                let mut i = 1;
                while i < 30 {
                    let wd1 = (Q6[i] * band0.det) >> 12;
                    if wd < wd1 {
                        break;
                    }
                    i += 1;
                }
                let ilow = if el < 0 { ILN[i] } else { ILP[i] };

                // Block 2L, INVQAL
                let ril = ilow >> 2;
                let wd2 = QM4[ril as usize];
                let dlow = (band0.det * wd2) >> 15;

                // Block 3L, LOGSCL
                let il4 = RL42[ril as usize];
                let wd = (band0.nb * 127) >> 7;
                // (the C's if/else-if clamp chain — identical semantics)
                band0.nb = (wd + WL[il4 as usize]).clamp(0, 18432);

                // Block 3L, SCALEL
                let wd1 = (band0.nb >> 6) & 31;
                let wd2 = 8 - (band0.nb >> 11);
                let wd3 = if wd2 < 0 {
                    ILB[wd1 as usize] << -wd2
                } else {
                    ILB[wd1 as usize] >> wd2
                };
                band0.det = wd3 << 2;

                block4(band0, dlow);
                ilow
            };
            let ihigh = {
                let band1 = &mut self.state.band[1];

                // Block 1H, SUBTRA
                let eh = saturate(xhigh - band1.s);

                // Block 1H, QUANTH
                let wd = if eh >= 0 { eh } else { -(eh + 1) };
                let wd1 = (564 * band1.det) >> 12;
                let mih = if wd >= wd1 { 2 } else { 1 };
                let ihigh = if eh < 0 { IHN[mih] } else { IHP[mih] };

                // Block 2H, INVQAH
                let wd2 = QM2[ihigh as usize];
                let dhigh = (band1.det * wd2) >> 15;

                // Block 3H, LOGSCH
                let ih2 = RH2[ihigh as usize];
                let wd = (band1.nb * 127) >> 7;
                // (the C's if/else-if clamp chain — identical semantics)
                band1.nb = (wd + WH[ih2 as usize]).clamp(0, 22528);

                // Block 3H, SCALEH
                let wd1 = (band1.nb >> 6) & 31;
                let wd2 = 10 - (band1.nb >> 11);
                let wd3 = if wd2 < 0 {
                    ILB[wd1 as usize] << -wd2
                } else {
                    ILB[wd1 as usize] >> wd2
                };
                band1.det = wd3 << 2;

                block4(band1, dhigh);
                ihigh
            };

            // BITS_PER_SAMPLE == 8 (hardcoded in the reference):
            // one byte per sample pair, no packing.
            let code = (ihigh << 6) | ilow;
            g722_data[g722_bytes] = code as u8;
            g722_bytes += 1;
        }
        g722_bytes
    }

    /// The transmit QMF: consume one sample pair, shift the history,
    /// produce the low/high band values. Returns `(xlow, xhigh)`.
    fn qmf(&mut self, s0: i16, s1: i16) -> (i32, i32) {
        let x = &mut self.state.x;
        // Shuffle the buffer down
        x.copy_within(2..24, 0);
        x[22] = s0 as i32;
        x[23] = s1 as i32;

        // Discard every other QMF output
        let mut sumeven = 0i32;
        let mut sumodd = 0i32;
        for i in 0..12 {
            sumodd += x[2 * i] * QMF_COEFFS[i];
            sumeven += x[2 * i + 1] * QMF_COEFFS[11 - i];
        }
        // Shift by 12 for the QMF DC gain (4096), plus 1 for summing two
        // filters, plus 1 for the 15-bit input to the algorithm.
        let xlow = (sumeven + sumodd) >> 14;
        let xhigh = (sumeven - sumodd) >> 14;
        (xlow, xhigh)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_matches_the_c_state() {
        let enc = Encoder::new(EncoderRate::RATE_64000);
        let st = enc.state_dump();
        assert_eq!(st.bits_per_sample, 8);
        assert_eq!(st.band[0].det, 32);
        assert_eq!(st.band[1].det, 8);
        assert_eq!(st.band[0].nb, 0);
        assert_eq!(st.band[0].s, 0);
        assert_eq!(st.x, [0; 24]);
        // 56000 → 7, 48000 → 6, anything else → 8 (the C else-branch).
        assert_eq!(
            Encoder::new(EncoderRate::RATE_56000)
                .state_dump()
                .bits_per_sample,
            7
        );
        assert_eq!(
            Encoder::new(EncoderRate::RATE_48000)
                .state_dump()
                .bits_per_sample,
            6
        );
    }

    #[test]
    fn silence_encodes_to_160_bytes_for_320_samples() {
        let mut enc = Encoder::new(EncoderRate::RATE_64000);
        let amp = [0i16; 320];
        let mut out = [0u8; 160];
        let n = enc.encode(&mut out, &amp);
        assert_eq!(n, 160, "one byte per sample pair");
        // Silence on a fresh encoder: codes stay in the low band's
        // zero region; verify determinism, not exact values (the
        // differential test pins exact bytes against the C reference).
        let again = {
            let mut enc2 = Encoder::new(EncoderRate::RATE_64000);
            let mut out2 = [0u8; 160];
            enc2.encode(&mut out2, &amp);
            out2
        };
        assert_eq!(out, again, "deterministic");
    }

    #[test]
    fn state_persists_across_calls() {
        let mut enc = Encoder::new(EncoderRate::RATE_64000);
        let first: Vec<i16> = (0..320).map(|i| (i * 137 % 3000 - 1500) as i16).collect();
        let mut out1 = [0u8; 160];
        enc.encode(&mut out1, &first);
        let state_after_first = *enc.state_dump();

        // A second call must continue from that state (not reset): the
        // same input again now encodes differently.
        let mut out2 = [0u8; 160];
        enc.encode(&mut out2, &first);
        assert_ne!(out1, out2, "state carried over changes the encoding");
        let state_after_second = *enc.state_dump();
        assert_ne!(state_after_first, state_after_second);

        // Splitting an even stream at an even boundary is equivalent to
        // one call: QMF history carries over cleanly (also asserted
        // differentially against the C reference with chunk sizes
        // 320/160/64).
        let stream: Vec<i16> = (0..320).map(|i| ((i * 73) % 8000 - 4000) as i16).collect();
        let mut whole = Encoder::new(EncoderRate::RATE_64000);
        let mut out_whole = [0u8; 160];
        whole.encode(&mut out_whole, &stream);
        let mut split = Encoder::new(EncoderRate::RATE_64000);
        let (a, b) = stream.split_at(160);
        let mut out_a = [0u8; 80];
        let mut out_b = [0u8; 80];
        split.encode(&mut out_a, a);
        split.encode(&mut out_b, b);
        let joined: Vec<u8> = out_a.iter().chain(out_b.iter()).copied().collect();
        assert_eq!(out_whole.to_vec(), joined, "even split == whole");
        assert_eq!(*whole.state_dump(), *split.state_dump());
    }

    #[test]
    fn extremes_do_not_panic_and_stay_deterministic() {
        for amp in [
            vec![32767i16; 320],
            vec![-32768i16; 320],
            (0..320)
                .map(|i| if i % 2 == 0 { 32767 } else { -32768 })
                .collect(),
        ] {
            let mut enc = Encoder::new(EncoderRate::RATE_64000);
            let mut out = [0u8; 160];
            let n = enc.encode(&mut out, &amp);
            assert_eq!(n, 160);
            let mut enc2 = Encoder::new(EncoderRate::RATE_64000);
            let mut out2 = [0u8; 160];
            enc2.encode(&mut out2, &amp);
            assert_eq!(out, out2);
        }
    }

    #[test]
    fn odd_tail_sample_is_left_unconsumed() {
        // The C reference reads out of bounds for odd lengths (its own
        // TODO); this port consumes only complete pairs.
        let mut enc = Encoder::new(EncoderRate::RATE_64000);
        let amp: Vec<i16> = (0..321).map(|i| (i * 11 % 2000 - 1000) as i16).collect();
        let mut out = [0u8; 160];
        let n = enc.encode(&mut out, &amp);
        assert_eq!(n, 160);
    }
}
