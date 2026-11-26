// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The G.722 codec boundary and the ASHA audio wire format.
//!
//! Where encoding occurs today (traced, not assumed):
//!
//! * **Encoding** happens in the C++ PipeWire sink (`Side.cxx`): for
//!   every audio tick it pulls one `RawS16` frame (320 L + 320 R
//!   samples) from the combiner's output and encodes each channel
//!   with the **bundled SpanDSP-derived G.722 encoder**
//!   (`g722/g722_encode.c`, locally modified), emitting one byte per
//!   input sample at the 64 kbit/s rate (the 16 kHz sample mode; the
//!   24/32/40/48 kbit/s and multi-frame variants are compiled out).
//! * **Decoding** does not exist on this side: hearing aids decode;
//!   the manager only ever encodes.
//! * **Framing** is separate from the codec: `AudioPacket` is a
//!   161-byte frame (one `seq` byte + 160 data bytes — one channel of
//!   one 20 ms tick) written to the ASHA audio characteristic
//!   out-of-band (L2CAP CoC), with the sequence number wrapping at
//!   256.
//! * The **Rust encoder** (`asha-g722`) is the bit-exact port of the
//!   same bundled encoder (verified byte-for-byte against the C
//!   reference in of the migration); this crate exposes it as
//!   THE codec implementation for the Rust audio path — no new codec
//!   is invented here.
//!
//! Port of the wire definitions found in the sink's `Side.hh`,
//! `Side.cxx` (the `Control` namespace) and `AudioPacket.hh`.

pub use asha_g722::{Band, Encoder, EncoderRate};

/// One ASHA audio frame: sequence byte + 160 payload bytes.
pub const AUDIO_PACKET_SIZE: usize = 160;

/// One raw 20 ms frame from the combiner: 320 samples per channel.
pub const RAW_SAMPLE_COUNT: usize = 320;

/// The codec identifier in the AudioControlPoint Start packet
/// (`Side.cxx`: `G722_16KHZ = 1`).
pub const CODEC_G722_16KHZ: u8 = 1;

/// AudioControlPoint opcodes (`Side.cxx`, `namespace Control`).
pub const CONTROL_START: u8 = 1; // followed by codec, audiotype, volume, otherstate
pub const CONTROL_STOP: u8 = 2; // no other args
