// SPDX-FileCopyrightText: 2026 Ja4e
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Last GUI-requested volume (`core/requested_volume.py`): one runtime
//! holder shared by the GATT trigger and the ASHA sink launch profile.
//!
//! The holder records the REQUEST (the `ManualGattTrigger` event the GTK
//! UI publishes), not the write outcome. Invalid bytes are ignored.
//! Runtime state only — never persisted, never written back into the
//! config file, and it does not touch the per-device remembered volumes
//! or the configured GATT.VOLUME_* settings.

use crate::poison::PoisonPolicy;
use std::sync::Mutex;

use regex::Regex;
use std::sync::OnceLock;

/// One ASHA volume byte is one signed 8-bit two's-complement integer
/// (unsigned_byte = signed_volume & 0xFF, verified in the sink). These
/// constants document that protocol and are the defaults of the
/// registered ASHA.VOLUME_BYTE_* settings.
pub const HEX_BASE: u32 = 16;
pub const INT8_SIGN_BOUNDARY: i64 = 0x80;
pub const INT8_MODULUS: i64 = 256;

/// The manual-GATT volume grammar (`ManualGattSettings.VOLUME_PATTERN`):
/// one hex byte, optional 0x/0X prefix.
// INVARIANT: the pattern is a fixed compile-time literal; Regex::new cannot
// fail at runtime.
#[allow(clippy::expect_used)]
fn volume_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"^(?:0[xX])?[0-9a-fA-F]{2}$")
            .expect("the volume pattern literal is a valid regex")
    })
}

/// Convert a hex byte (e.g. `"0xC0"`) to the signed `--volume` value:
/// 0x80..0xFF map to -128..-1, 0x00..0x7F map to 0..127 (the exact
/// inverse of the sink's encoding).
pub fn hex_to_volume(hex_str: &str) -> Option<i64> {
    let digits = hex_str
        .trim()
        .strip_prefix("0x")
        .or_else(|| hex_str.trim().strip_prefix("0X"))
        .unwrap_or(hex_str.trim());
    let h = i64::from_str_radix(digits, HEX_BASE).ok()?;
    Some(if h >= INT8_SIGN_BOUNDARY {
        h - INT8_MODULUS
    } else {
        h
    })
}

/// Decode parameters captured from the registered ASHA.VOLUME_BYTE_*
/// settings; the defaults reproduce `hex_to_volume` exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeByteSettings {
    pub base: u32,
    pub sign_boundary: i64,
    pub modulus: i64,
    /// Python format string; only the canonical `'0x%02X'` spelling is
    /// accepted by this port (the registered default).
    pub uppercase_hex: bool,
}

impl Default for VolumeByteSettings {
    fn default() -> Self {
        Self {
            base: HEX_BASE,
            sign_boundary: INT8_SIGN_BOUNDARY,
            modulus: INT8_MODULUS,
            uppercase_hex: true,
        }
    }
}

/// Thread-safe holder for the last GUI-requested ASHA volume byte.
pub struct RequestedVolumeState {
    settings: VolumeByteSettings,
    inner: Mutex<Option<String>>,
}

impl Default for RequestedVolumeState {
    fn default() -> Self {
        Self::new(VolumeByteSettings::default())
    }
}

impl RequestedVolumeState {
    pub fn new(settings: VolumeByteSettings) -> Self {
        Self {
            settings,
            inner: Mutex::new(None),
        }
    }

    /// Record one GUI request; `true` when it was accepted. Accepts
    /// exactly the manual-GATT volume grammar and normalizes to the
    /// canonical `'0x%02X'` form; anything else is ignored without
    /// raising.
    pub fn record(&self, volume: &str) -> bool {
        let candidate = volume.trim();
        if !volume_pattern().is_match(candidate) {
            return false;
        }
        // Grammar-fixed hex decode of the incoming request (the grammar
        // already bounds the shape; strip the optional 0x/0X prefix),
        // re-spelled in the canonical form.
        let digits = candidate
            .strip_prefix("0x")
            .or_else(|| candidate.strip_prefix("0X"))
            .unwrap_or(candidate);
        let value = match u32::from_str_radix(digits, HEX_BASE) {
            Ok(v) => v,
            Err(_) => return false,
        };
        let normalized = if self.settings.uppercase_hex {
            format!("0x{value:02X}")
        } else {
            format!("0x{value:02x}")
        };
        *self.inner.lock_recover() = Some(normalized);
        true
    }

    /// The last requested byte as canonical hex (`"0xC0"`), or `None`.
    pub fn volume(&self) -> Option<String> {
        self.inner.lock_recover().clone()
    }

    /// The last requested byte decoded for the sink's `--volume` flag.
    /// A spelling the configured base cannot decode is never fatal: the
    /// override is skipped (`None`) and the configured launch value
    /// stands.
    pub fn signed_volume(&self) -> Option<i64> {
        let volume = self.inner.lock_recover().clone()?;
        let digits = volume
            .strip_prefix("0x")
            .or_else(|| volume.strip_prefix("0X"))
            .unwrap_or(&volume);
        let h = i64::from_str_radix(digits, self.settings.base).ok()?;
        Some(if h >= self.settings.sign_boundary {
            h - self.settings.modulus
        } else {
            h
        })
    }

    /// Forget the request (shutdown/test isolation).
    pub fn clear(&self) {
        *self.inner.lock_recover() = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_to_volume_twos_complement() {
        assert_eq!(hex_to_volume("0x00"), Some(0));
        assert_eq!(hex_to_volume("0x7F"), Some(127));
        assert_eq!(hex_to_volume("0x80"), Some(-128));
        assert_eq!(hex_to_volume("0xC0"), Some(-64));
        assert_eq!(hex_to_volume("0xFF"), Some(-1));
        assert_eq!(hex_to_volume("garbage"), None);
    }

    #[test]
    fn record_accepts_the_gatt_volume_grammar_only() {
        let state = RequestedVolumeState::default();
        assert!(state.record("0xC0"));
        assert_eq!(state.volume(), Some("0xC0".to_string()));
        assert_eq!(state.signed_volume(), Some(-64));
        // Optional prefix, either case, surrounding whitespace.
        assert!(state.record(" ff "));
        assert_eq!(state.volume(), Some("0xFF".to_string()));
        assert_eq!(state.signed_volume(), Some(-1));
        // Rejected shapes: three digits, one digit, wrong prefix, empty.
        assert!(!state.record("0x0FF"));
        assert!(!state.record("0xF"));
        assert!(!state.record("0b11"));
        assert!(!state.record(""));
        // The last ACCEPTED value survives rejected attempts.
        assert_eq!(state.volume(), Some("0xFF".to_string()));
        state.clear();
        assert_eq!(state.volume(), None);
        assert_eq!(state.signed_volume(), None);
    }

    #[test]
    fn configured_decode_parameters_generalize() {
        let state = RequestedVolumeState::new(VolumeByteSettings {
            base: 16,
            sign_boundary: 64,
            modulus: 128,
            uppercase_hex: true,
        });
        assert!(state.record("0x40"));
        assert_eq!(state.signed_volume(), Some(64 - 128));
        assert!(state.record("0x3F"));
        assert_eq!(state.signed_volume(), Some(63));
    }
}
