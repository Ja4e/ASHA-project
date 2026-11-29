// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The native ASHA sink, ported from the C++ `asha/` tree of
//! `asha_pipewire_sink-forwarding-gate` (8.5k LOC + pw/ wrappers).
//!
//! # Module map (C++ → Rust)
//!
//! | C++ | Rust | kind |
//! |---|---|---|
//! | `AudioPacket.hh` | [`audio`] | pure |
//! | `ForwardingGate.hh` | [`gate`] | pure (lock-free core) |
//! | `Side.cxx/.hh` (state machine + ASHA props + ACP commands) | [`side`] | pure |
//! | `Side.cxx` L2CAP CoC socket (bluez headers) | [`linux`] behind `linux` feature | Linux |
//! | `Device.cxx/.hh` | [`device`] | pure (single-owner state machine) |
//! | `Buffer.hh`, `BufferNone/Poll/Threaded/Timed` | [`buffer`] | pure |
//! | `Asha.cxx/.hh` (aggregator) | [`aggregator`] | pure |
//! | `Config.cxx/.hh` | [`config`] | pure |
//! | `ControlServer.cxx` | **`asha-protocol` crate** (single source of truth; wiring here in [`control`]) | pure |
//! | `Bluetooth*.cxx`, `GattProfile`, `Characteristic`, `ObjectManager`, `Properties`, `Gatt.hh` | deferred to the `asha-bluetooth` phase (needs D-Bus; the trait boundary is [`side::SideTransport`]) | Linux/D-Bus |
//! | `RawHci.cxx` | deferred (raw HCI sockets, CAP_NET_RAW; connection-parameter optimization only — the sink degrades gracefully without it) | Linux/hardware |
//! | `pw/Stream.cxx`, `pw/Thread.cxx`, `pipewire_sink.cxx` | deferred (needs libpipewire-0.3 + SPA headers, absent in this sandbox); the audio frontend feeds [`buffer::Buffer`] exactly like `pw::Stream`'s data callback did | Linux/hardware |
//! | `gui/` | deferred to the `asha-gui` phase | — |
//!
//! # Threading model (as documented in Device.hh, preserved)
//!
//! The device state machine is single-owner: every transition
//! (add/remove side, start/stop results, restart, start/stop requests)
//! runs on the sink's main thread. Cross-thread access is exactly what
//! the C++ allowed: [`device::Device::send_audio`] from the audio
//! frontend (buffer delivery thread / PipeWire callback), which
//! serializes against the state machine through one mutex — the C++
//! split (gate send-mutex → encoder mutex → sides mutex, always taken in
//! that order, bounded by one non-blocking frame) collapses to a single
//! leaf mutex here with the same serialization and the same bound.
//!
//! # G.722
//!
//! The encoder is [`asha_g722`] (bit-exact against the bundled C
//! reference; 15 differential cases, 799 calls, 109,600 bytes). It is
//! never reimplemented here. One independent encoder per ear, continuous
//! across packets, reset (with the sequence counter) on every ASHA
//! (re)start — exactly `Device::Start()`.

pub mod aggregator;
pub mod audio;
pub mod buffer;
pub mod config;
pub mod control;
pub mod device;
pub mod gate;
// The pause-hold policy (ASHA.SILENCE_HOLD_SECONDS / _FOREVER): pure
// Buffer-boundary logic, deliberately OUTSIDE the `pipewire` feature
// so its contract stays compilable and testable without libpipewire
// (pw.rs's PAUSED arm calls into it).
pub mod pause_hold;
#[cfg(feature = "pipewire")]
pub mod pw;
pub mod side;
pub mod stats;

#[cfg(feature = "linux")]
pub mod linux;

/// Monotonic nanoseconds (`Now()` in the C++).
#[inline]
pub fn now_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid out-pointer; CLOCK_MONOTONIC is a kernel
    // constant.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    (ts.tv_sec as u64).wrapping_mul(1_000_000_000) + ts.tv_nsec as u64
}

/// The amount of time represented by a 160-byte packet (20 ms, ns).
pub const ASHA_PACKET_TIME_NS: u64 = 20_000_000;
/// The audio depth an ASHA device can buffer (8 packets = 160 ms, ns).
pub const ASHA_STREAM_DEPTH_NS: u64 = ASHA_PACKET_TIME_NS * 8;
