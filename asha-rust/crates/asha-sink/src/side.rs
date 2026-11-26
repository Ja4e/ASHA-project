// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! One hearing-aid side (`Side.cxx/.hh`): the ASHA property record, the
//! GATT characteristic UUIDs and ACP control-point command encoding, the
//! Side state machine, and the [`SideTransport`] boundary the Bluetooth
//! Layer implements.
//!
//! The production transport (BlueZ GATT + L2CAP CoC socket) is split:
//! The GATT half belongs to the future `asha-bluetooth` crate (D-Bus),
//! The L2CAP audio-socket half is [`crate::linux`] behind the `linux`
//! Feature. Unit tests provide a mock transport, exactly like the C++
//! `MockSide`.

use crate::audio::{AudioPacket, WriteStatus};

/// Capability bits (`Side.hh`).
pub const CAPABILITY_RIGHT_SIDE: u8 = 0x01;
pub const CAPABILITY_BINAURAL: u8 = 0x02;
pub const CAPABILITY_CSIS: u8 = 0x04;
/// Feature-map bit: audio streaming supported.
pub const FEATURE_STREAMING: u8 = 0x01;
/// ReadOnlyProperties codecs bit: G.722 @ 16 kHz.
pub const CODEC_G722_16KHZ: u16 = 0x02;

/// ASHA ReadOnlyProperties — the packed 15-byte GATT value the device
/// Publishes (`Side::AshaProps`, `__attribute__((packed))`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AshaProps {
    /// Must be 0x01.
    pub version: u8,
    /// Mask: 0x01 right side, 0x02 binaural, 0x04 CSIS.
    pub capabilities: u8,
    /// Same for paired devices.
    pub hi_sync_id: u64,
    /// 0x01: audio streaming supported.
    pub feature_map: u8,
    /// Ms delay before audio is rendered (sync purposes).
    pub render_delay: u16,
    /// Undocumented preparation delay.
    pub reserved: u16,
    /// 0x02 is G.722. No others are defined.
    pub codecs: u16,
}

impl AshaProps {
    /// Version(1) + capabilities(1) + hi_sync_id(8) + feature_map(1) +
    /// Render_delay(2) + reserved(2) + codecs(2), packed.
    pub const WIRE_LEN: usize = 17;

    /// Parse the packed little-endian GATT value (the C `memcpy` into
    /// The packed struct; `ReadProperties` requires exactly
    /// `sizeof(AshaProps)` bytes).
    pub fn from_wire(data: &[u8]) -> Option<Self> {
        if data.len() != Self::WIRE_LEN {
            return None;
        }
        Some(Self {
            version: data[0],
            capabilities: data[1],
            hi_sync_id: u64::from_le_bytes(data[2..10].try_into().ok()?),
            feature_map: data[10],
            render_delay: u16::from_le_bytes(data[11..13].try_into().ok()?),
            reserved: u16::from_le_bytes(data[13..15].try_into().ok()?),
            codecs: u16::from_le_bytes(data[15..17].try_into().ok()?),
        })
    }
}

/// The ASHA GATT characteristic UUIDs (`Side.cxx` anonymous namespace).
pub mod uuids {
    pub const ASHA_READ_ONLY_PROPERTIES: &str = "6333651e-c481-4a3e-9169-7c902aad37bb";
    pub const ASHA_AUDIO_CONTROL_POINT: &str = "f0d4de7e-4a88-476c-9d9f-1937b0996cc0";
    pub const ASHA_AUDIO_STATUS: &str = "38663f1a-e711-4cac-b641-326b56404837";
    pub const ASHA_VOLUME: &str = "00e4ca9e-ab14-41e4-8823-f9e70c7e91df";
    pub const ASHA_LE_PSM_OUT: &str = "2d410339-82b6-42aa-b34e-e2e01df8cc1a";
    // Useful non-ASHA characteristics.
    pub const HA_STATUS: &str = "38278651-76d7-4dee-83d8-894f3fa6bb99";
    pub const EXTERNAL_VOLUME: &str = "f3f594f9-e210-48f3-85e2-4b0cf235a9d3";
    pub const BATTERY_10: &str = "24e1dff3-ae90-41bf-bfbd-2cf8df42bf87";
    pub const BATTERY_100: &str = "60fb6208-9b02-468e-aba8-b702dd6f543a";
}

/// Audio Control Point opcodes (`Side.cxx` `namespace Control`).
pub mod control {
    /// Followed by codec, audiotype, volume, otherstate.
    pub const START: u8 = 1;
    /// No other args.
    pub const STOP: u8 = 2;
    /// Connection status, or parameter update with interval.
    pub const STATUS: u8 = 3;
}

/// Control STATUS sub-values (`namespace Update`).
pub mod update {
    pub const OTHER_DISCONNECTED: u8 = 0;
    pub const OTHER_CONNECTED: u8 = 1;
    pub const PARAMETERS_UPDATED: u8 = 2;
}

/// The AudioStatus notification codes (`Side::Status`).
///
/// The spec's status code is a SIGNED byte (0 OK, -1 unknown command,
/// -2 illegal parameters; the C++ enum adds -128 call-failed), so the
/// On-wire values are the two's-complement bytes: 255 (0xFF), 254
/// (0xFE), 128 (0x80). The C enum's negative values must NOT be cast
/// To positive here — a real aid's "illegal parameters" answer arrives
/// As 254, never as 2 (field fix; see
/// Asha-sink-app/src/main.rs, the notification decoder).
pub mod status {
    pub const STATUS_OK: u8 = 0;
    /// The C enum's -1, on the wire 0xFF.
    pub const UNKNOWN_COMMAND: u8 = 255;
    /// The C enum's -2, on the wire 0xFE.
    pub const ILLEGAL_PARAMETER: u8 = 254;
    /// The C enum's -128, on the wire 0x80.
    pub const CALL_FAILED: u8 = 128;
}

/// The side state machine (`Side::SideState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SideState {
    /// Waiting for the side to establish its CoC connection.
    #[default]
    Init,
    /// No audio streaming, but ready.
    Stopped,
    /// Start issued, waiting for acknowledgement.
    WaitingForStream,
    /// Currently streaming audio.
    Streaming,
    /// Stop received and issued; transitions to Stopped next.
    WaitingForStop,
}

/// `Side::Start`'s codec argument: G.722 @ 16 kHz (the only codec).
pub const ACP_CODEC_G722_16KHZ: u8 = 1;

/// The ACP Start payload (`Side::Start`): opcode, codec, audiotype,
/// Volume, otherstate.
pub fn acp_start_payload(volume: i8, other_connected: bool) -> [u8; 5] {
    [
        control::START,
        ACP_CODEC_G722_16KHZ,
        0,
        volume as u8,
        u8::from(other_connected),
    ]
}

/// The ACP Stop payload: opcode only.
pub fn acp_stop_payload() -> [u8; 1] {
    [control::STOP]
}

/// The ACP Status payload for the other-side connection state.
pub fn acp_other_connected_payload(connected: bool) -> [u8; 2] {
    [
        control::STATUS,
        if connected {
            update::OTHER_CONNECTED
        } else {
            update::OTHER_DISCONNECTED
        },
    ]
}

/// The ACP Status payload for a connection-parameter update.
pub fn acp_parameters_updated_payload(interval: u8) -> [u8; 3] {
    [control::STATUS, update::PARAMETERS_UPDATED, interval]
}

/// The Bluetooth transport half of a side — what `Side`'s GATT
/// Characteristic writes and its L2CAP socket do, as one boundary the
/// BlueZ backend (`asha-bluetooth`) and the tests implement.
///
/// State transitions stay inside the transport, mirroring the C++:
/// `start`/`stop` issue the ACP write and move the side to
/// `WaitingForStream`/`WaitingForStop`; [`crate::device::Device`]
/// Completes the transition when the write / the AudioStatus
/// Notification lands (`on_start_status` / `on_stop_write`).
pub trait SideTransport: Send {
    /// Send ACP Start. Returns whether the write was issued.
    fn start(&mut self, other_connected: bool, volume: i8) -> bool;
    /// Send ACP Stop.
    fn stop(&mut self) -> bool;
    /// Send the other-side connection status.
    fn update_other_connected(&mut self, connected: bool) -> bool;
    /// Send the connection-parameter update notice.
    fn update_connection_parameters(&mut self, interval: u8) -> bool;
    /// Set the stream volume (-128..=0; the ACP Start volume byte and
    /// The volume characteristic, plus the persisted config item).
    fn set_stream_volume(&mut self, volume: i8);

    /// Set the microphone (external) volume (0..=255; the External
    /// Volume characteristic write). Backends without the
    /// characteristic report `false` and change nothing
    /// (`Side::SetMicrophoneVolume`).
    fn set_microphone_volume(&mut self, volume: u8) -> bool;

    /// Write one 161-byte audio frame on the L2CAP CoC socket
    /// (`Side::WriteAudioFrame`, full status mapping).
    fn write_audio_frame(&mut self, packet: &AudioPacket) -> WriteStatus;

    /// The write-readiness check `Device::SendAudioImpl` performs with
    /// `poll(POLLOUT)` on every side socket before encoding: true when
    /// Every socket would accept a frame right now.
    fn poll_writable(&self) -> bool;

    /// The current side state.
    fn state(&self) -> SideState;
    /// Set the side state (the completion paths of the state machine;
    /// The transport owns the field).
    fn set_state(&mut self, s: SideState);
    /// The side's ReadOnlyProperties (side selection, hi_sync_id).
    fn props(&self) -> &AshaProps;

    /// Reconnect the side's L2CAP CoC socket: close the dead socket
    /// And re-establish the CoC . A fresh LE Credit
    /// Connection Response grants a fresh initial-credit pool — the
    /// Only host-side way to revive an aid whose credit re-grant
    /// Engine stopped mid-session (the 00:53 field log: the aid
    /// ACCEPTED a fresh ACP Start and still granted zero credits, so
    /// No ACP-level restart can recover it). False when the transport
    /// Cannot reconnect (mocks, non-BlueZ backends); the caller then
    /// Falls back to the ACP-level restart.
    ///
    /// On success the transport must clear its ready-to-receive flag
    /// (pre-Start frames on a fresh CoC would burn the new initial
    /// Credit pool before streaming begins) and leave the side state
    /// Alone — the caller's local re-sync + fresh Start sequence owns
    /// The state machine from here.
    fn reconnect_coc(&mut self) -> bool {
        false
    }
}

/// A side is the right ear when the right-side capability bit is set
/// (`Side::Right`).
pub fn is_right(props: &AshaProps) -> bool {
    props.capabilities & CAPABILITY_RIGHT_SIDE != 0
}
